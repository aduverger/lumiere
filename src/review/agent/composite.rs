//! Routes agent discovery, lifecycle, and messaging across one live multiplexer
//! host and zero or more headless session harnesses using prefixed opaque target IDs.

use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use super::headless::{
    active_session_target, find_harness_target, list_harness_targets, HeadlessHarness,
    HeadlessSession,
};
use super::{AgentHost, AgentStatus, AgentTarget, AgentTargetKind, PromptMode, ReviewScope};

const LIVE_PREFIX: &str = "live";

struct ActiveHeadlessSlot {
    slot_idx: usize,
    session: Arc<dyn HeadlessSession>,
}

pub(super) struct CompositeHost {
    live: Box<dyn AgentHost>,
    harnesses: Vec<Box<dyn HeadlessHarness>>,
    active_headless: Mutex<Option<ActiveHeadlessSlot>>,
    #[cfg(test)]
    host_name: &'static str,
}

impl CompositeHost {
    pub(super) fn new(live: Box<dyn AgentHost>, harnesses: Vec<Box<dyn HeadlessHarness>>) -> Self {
        #[cfg(test)]
        let host_name = live.name();
        Self {
            live,
            harnesses,
            active_headless: Mutex::new(None),
            #[cfg(test)]
            host_name,
        }
    }

    pub(super) fn headless_only(harnesses: Vec<Box<dyn HeadlessHarness>>) -> Self {
        Self {
            live: Box::new(super::NoopHost),
            harnesses,
            active_headless: Mutex::new(None),
            #[cfg(test)]
            host_name: "headless",
        }
    }

    fn encode(prefix: &str, inner_id: &str) -> String {
        format!("{prefix}:{inner_id}")
    }

    fn prefix_target(prefix: &str, mut target: AgentTarget) -> AgentTarget {
        target.id = Self::encode(prefix, &target.id);
        if let AgentTargetKind::Session(ref mut info) = target.kind {
            if let Some(parent_id) = info.parent_id.as_deref() {
                info.parent_id = Some(Self::encode(prefix, parent_id));
            }
        }
        target
    }

    fn find_headless_slot(&self, prefix: &str) -> Option<(usize, &dyn HeadlessHarness)> {
        self.harnesses
            .iter()
            .enumerate()
            .find_map(|(idx, harness)| {
                (harness.kind().as_str() == prefix).then_some((idx, harness.as_ref()))
            })
    }

    fn active_session_for(&self, slot_idx: usize) -> Option<Arc<dyn HeadlessSession>> {
        let active = self
            .active_headless
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        active
            .as_ref()
            .filter(|slot| slot.slot_idx == slot_idx)
            .map(|slot| Arc::clone(&slot.session))
    }

    fn detach_active_headless(&self) {
        let active = self
            .active_headless
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(slot) = active {
            slot.session.detach();
        }
    }
}

impl Drop for CompositeHost {
    fn drop(&mut self) {
        self.detach_active();
    }
}

impl AgentHost for CompositeHost {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        self.host_name
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let (live_targets, per_harness) = if self.harnesses.is_empty() {
            (self.live.list_agents(scope), Vec::new())
        } else {
            thread::scope(|s| {
                let harness_handles: Vec<_> = self
                    .harnesses
                    .iter()
                    .map(|harness| {
                        let prefix = harness.kind().as_str();
                        let handle = s.spawn(|| list_harness_targets(harness.as_ref(), scope));
                        (prefix, handle)
                    })
                    .collect();

                let live_targets = self.live.list_agents(scope);
                let per_harness: Vec<_> = harness_handles
                    .into_iter()
                    .map(|(prefix, handle)| (prefix, handle.join().unwrap_or_default()))
                    .collect();
                (live_targets, per_harness)
            })
        };

        let mut targets: Vec<AgentTarget> = live_targets
            .into_iter()
            .map(|target| Self::prefix_target(LIVE_PREFIX, target))
            .collect();
        let mut new_sessions = Vec::new();
        let mut existing_sessions = Vec::new();
        for (prefix, harness_targets) in per_harness {
            for target in harness_targets {
                let prefixed = Self::prefix_target(prefix, target);
                if prefixed.session_info().is_some_and(|info| info.is_new) {
                    new_sessions.push(prefixed);
                } else {
                    existing_sessions.push(prefixed);
                }
            }
        }
        let ranked_existing = super::rank_targets(existing_sessions.into_iter().map(|target| {
            let key = (
                scope.match_cwd(&target.cwd),
                target
                    .session_info()
                    .and_then(|info| info.updated_at)
                    .unwrap_or(0),
            );
            (key, target)
        }));
        targets.extend(new_sessions);
        targets.extend(ranked_existing);
        targets
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if let Some((prefix, inner)) = target_hint.split_once(':') {
            if prefix == LIVE_PREFIX {
                return self
                    .live
                    .find_agent(inner)
                    .map(|target| Self::prefix_target(LIVE_PREFIX, target));
            }
            if let Some((slot_idx, harness)) = self.find_headless_slot(prefix) {
                let active = self.active_session_for(slot_idx);
                if let Some(target) = find_harness_target(harness, active.as_deref(), inner) {
                    return Some(Self::prefix_target(prefix, target));
                }
            }
        }

        if let Some(target) = self.live.find_agent(target_hint) {
            return Some(Self::prefix_target(LIVE_PREFIX, target));
        }

        for (slot_idx, harness) in self.harnesses.iter().enumerate() {
            let active = self.active_session_for(slot_idx);
            if let Some(target) =
                find_harness_target(harness.as_ref(), active.as_deref(), target_hint)
            {
                return Some(Self::prefix_target(harness.kind().as_str(), target));
            }
        }

        None
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let (prefix, inner) = id.split_once(':')?;
        if prefix == LIVE_PREFIX {
            return self.live.inspect_agent(inner);
        }
        let (slot_idx, harness) = self.find_headless_slot(prefix)?;
        let session = self.active_session_for(slot_idx)?;
        if session.info().id != inner {
            return None;
        }
        Some(AgentStatus::known(harness.kind(), session.current_state()))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let Some((prefix, inner)) = id.split_once(':') else {
            return Err(format!("invalid agent target id: {id}"));
        };
        if prefix == LIVE_PREFIX {
            return self.live.send_message(inner, message);
        }
        let Some((slot_idx, _)) = self.find_headless_slot(prefix) else {
            return Err(format!("unknown agent host: {prefix}"));
        };
        let Some(session) = self
            .active_session_for(slot_idx)
            .filter(|session| session.info().id == inner)
        else {
            return Err(format!("{prefix} session is not attached"));
        };
        session.send_message(message)
    }

    fn prompt_mode(&self, id: &str) -> PromptMode {
        let Some((prefix, inner)) = id.split_once(':') else {
            return PromptMode::ShellCli;
        };
        if prefix == LIVE_PREFIX {
            return self.live.prompt_mode(inner);
        }
        self.find_headless_slot(prefix)
            .map_or(PromptMode::ShellCli, |(_, harness)| harness.prompt_mode())
    }

    fn attach_agent(&self, id: &str, scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        let Some((prefix, inner)) = id.split_once(':') else {
            return Err(format!("invalid agent target id: {id}"));
        };
        if prefix == LIVE_PREFIX {
            self.detach_active_headless();
            return self
                .live
                .attach_agent(inner, scope)
                .map(|opt| opt.map(|target| Self::prefix_target(LIVE_PREFIX, target)));
        }
        let Some((slot_idx, harness)) = self.find_headless_slot(prefix) else {
            return Err(format!("unknown agent host: {prefix}"));
        };
        self.detach_active_headless();
        let session = harness.attach(inner, scope)?;
        let target =
            active_session_target(harness.kind(), &session.info(), session.current_state());
        *self
            .active_headless
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some(ActiveHeadlessSlot { slot_idx, session });
        Ok(Some(Self::prefix_target(prefix, target)))
    }

    fn detach_agent(&self, id: &str) {
        let Some((prefix, inner)) = id.split_once(':') else {
            return;
        };
        if prefix == LIVE_PREFIX {
            self.live.detach_agent(inner);
            return;
        }
        let Some((slot_idx, _)) = self.find_headless_slot(prefix) else {
            return;
        };
        let to_stop = {
            let mut active = self
                .active_headless
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if active
                .as_ref()
                .is_some_and(|slot| slot.slot_idx == slot_idx && slot.session.info().id == inner)
            {
                active.take()
            } else {
                None
            }
        };
        if let Some(slot) = to_stop {
            slot.session.detach();
        }
    }

    fn detach_active(&self) {
        self.detach_active_headless();
        for harness in &self.harnesses {
            harness.shutdown();
        }
    }
}
