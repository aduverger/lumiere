//! Routes agent discovery, lifecycle, and messaging across one live multiplexer
//! host and zero or more headless session hosts using prefixed opaque target IDs.

use std::sync::{Mutex, PoisonError};

use super::{AgentHost, AgentStatus, AgentTarget, AgentTargetKind, ReviewScope};

const LIVE_PREFIX: &str = "live";

pub(super) struct CompositeHost {
    live: Box<dyn AgentHost>,
    headless: Vec<(&'static str, Box<dyn AgentHost>)>,
    active_headless: Mutex<Option<(usize, String)>>,
    #[cfg(test)]
    host_name: &'static str,
}

impl CompositeHost {
    pub(super) fn new(
        live: Box<dyn AgentHost>,
        headless: Vec<(&'static str, Box<dyn AgentHost>)>,
    ) -> Self {
        #[cfg(test)]
        let host_name = live.name();
        Self {
            live,
            headless,
            active_headless: Mutex::new(None),
            #[cfg(test)]
            host_name,
        }
    }

    pub(super) fn headless_only(headless: Vec<(&'static str, Box<dyn AgentHost>)>) -> Self {
        Self {
            live: Box::new(super::NoopHost),
            headless,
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

    fn find_headless_slot(&self, prefix: &str) -> Option<(usize, &dyn AgentHost)> {
        self.headless
            .iter()
            .enumerate()
            .find_map(|(idx, (slot_prefix, host))| {
                (*slot_prefix == prefix).then_some((idx, host.as_ref()))
            })
    }

    fn detach_active_headless(&self) {
        let active = self
            .active_headless
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((slot_idx, inner_id)) = active {
            if let Some((_, host)) = self.headless.get(slot_idx) {
                host.detach_agent(&inner_id);
            }
        }
    }
}

impl Drop for CompositeHost {
    fn drop(&mut self) {
        self.detach_active_headless();
    }
}

impl AgentHost for CompositeHost {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        self.host_name
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let mut targets: Vec<AgentTarget> = self
            .live
            .list_agents(scope)
            .into_iter()
            .map(|target| Self::prefix_target(LIVE_PREFIX, target))
            .collect();
        let mut new_sessions = Vec::new();
        let mut existing_sessions = Vec::new();
        for (prefix, host) in &self.headless {
            for target in host.list_agents(scope) {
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
            if let Some((_, host)) = self.find_headless_slot(prefix) {
                if let Some(target) = host.find_agent(inner) {
                    return Some(Self::prefix_target(prefix, target));
                }
            }
        }

        if let Some(target) = self.live.find_agent(target_hint) {
            return Some(Self::prefix_target(LIVE_PREFIX, target));
        }

        for (prefix, host) in &self.headless {
            if let Some(target) = host.find_agent(target_hint) {
                return Some(Self::prefix_target(prefix, target));
            }
        }

        None
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let (prefix, inner) = id.split_once(':')?;
        if prefix == LIVE_PREFIX {
            return self.live.inspect_agent(inner);
        }
        let (_, host) = self.find_headless_slot(prefix)?;
        host.inspect_agent(inner)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let Some((prefix, inner)) = id.split_once(':') else {
            return Err(format!("invalid agent target id: {id}"));
        };
        if prefix == LIVE_PREFIX {
            return self.live.send_message(inner, message);
        }
        let Some((_, host)) = self.find_headless_slot(prefix) else {
            return Err(format!("unknown agent host: {prefix}"));
        };
        host.send_message(inner, message)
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
        let Some((slot_idx, host)) = self.find_headless_slot(prefix) else {
            return Err(format!("unknown agent host: {prefix}"));
        };
        self.detach_active_headless();
        let attached = host.attach_agent(inner, scope)?;
        if let Some(target) = attached {
            let active_inner = target.id.clone();
            *self
                .active_headless
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some((slot_idx, active_inner));
            Ok(Some(Self::prefix_target(prefix, target)))
        } else {
            Ok(None)
        }
    }

    fn detach_agent(&self, id: &str) {
        let Some((prefix, inner)) = id.split_once(':') else {
            return;
        };
        if prefix == LIVE_PREFIX {
            self.live.detach_agent(inner);
            return;
        }
        if let Some((slot_idx, host)) = self.find_headless_slot(prefix) {
            host.detach_agent(inner);
            let mut active = self
                .active_headless
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if active
                .as_ref()
                .is_some_and(|(idx, active_id)| *idx == slot_idx && active_id == inner)
            {
                *active = None;
            }
        }
    }

    fn detach_active(&self) -> bool {
        self.detach_active_headless();
        for (_, host) in &self.headless {
            host.detach_active();
        }
        true
    }
}
