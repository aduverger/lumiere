import assert from "node:assert/strict";
import { appendFileSync, chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import registerExtension, { resolveInPlaceTarget, splitShellArgs, withAgentArgs } from "./index.ts";

test("splitShellArgs parses quoted paths, escapes, empty strings, and rejects unterminated quotes", () => {
	assert.deepEqual(splitShellArgs(""), { args: [] });
	assert.deepEqual(splitShellArgs("   "), { args: [] });
	assert.deepEqual(splitShellArgs('diff --focus "src/my file.rs" --watch'), {
		args: ["diff", "--focus", "src/my file.rs", "--watch"],
	});
	assert.deepEqual(splitShellArgs("diff --focus 'dir/it'\\''s.rs'"), {
		args: ["diff", "--focus", "dir/it's.rs"],
	});
	assert.deepEqual(splitShellArgs(String.raw`--config /my\ dir/config.toml diff "a\"b\\c"`), {
		args: ["--config", "/my dir/config.toml", "diff", 'a"b\\c'],
	});
	assert.deepEqual(splitShellArgs('diff ""'), { args: ["diff", ""] });
	assert.deepEqual(splitShellArgs("diff \\\n  --watch"), { args: ["diff", "--watch"] });
	assert.deepEqual(splitShellArgs('diff --focus "src/\\\nfile.rs" \'a\\\nb\''), {
		args: ["diff", "--focus", "src/file.rs", "a\\\nb"],
	});
	assert.deepEqual(splitShellArgs("diff \\\r\n--watch"), { args: ["diff", "--watch"] });

	for (const bad of ["diff 'unterminated", 'diff "unterminated', 'diff "escaped\\', "diff trailing\\"]) {
		const parsed = splitShellArgs(bad);
		assert.ok("error" in parsed, `expected error for: ${bad}`);
	}
});

test("withAgentArgs handles leading global flags, existing agent flags, -- separator, and non-diff commands", () => {
	const mux = { name: "tmux", target: "%7" };

	assert.deepEqual(withAgentArgs(mux, ["diff", "--watch"]), [
		"diff",
		"--watch",
		"--agent-host",
		"tmux",
		"--agent-target",
		"%7",
	]);
	assert.deepEqual(withAgentArgs(undefined, ["diff", "--watch"]), [
		"diff",
		"--watch",
		"--agent-host",
		"headless",
		"--agent-target",
		"pi:new",
	]);
	assert.deepEqual(
		withAgentArgs(undefined, ["diff", "--watch"], "pi:direct:/tmp/sessions/s1.jsonl"),
		[
			"diff",
			"--watch",
			"--agent-host",
			"headless",
			"--agent-target",
			"pi:direct:/tmp/sessions/s1.jsonl",
		],
	);

	// Leading global flags (`--config`, `--vcs`) before `diff` still attach agent flags.
	assert.deepEqual(withAgentArgs(mux, ["--vcs", "git", "--config=/tmp/my.toml", "diff", "--watch"]), [
		"--vcs",
		"git",
		"--config=/tmp/my.toml",
		"diff",
		"--watch",
		"--agent-host",
		"tmux",
		"--agent-target",
		"%7",
	]);
	assert.deepEqual(withAgentArgs(mux, ["--config", "/tmp/c.toml", "diff", "--", "main..HEAD"]), [
		"--config",
		"/tmp/c.toml",
		"diff",
		"--agent-host",
		"tmux",
		"--agent-target",
		"%7",
		"--",
		"main..HEAD",
	]);

	// Existing explicit agent flags or non-diff subcommands are left untouched.
	assert.deepEqual(withAgentArgs(mux, ["--vcs=jj", "diff", "--agent-host=none"]), [
		"--vcs=jj",
		"diff",
		"--agent-host=none",
	]);
	assert.deepEqual(withAgentArgs(mux, ["diff", "--agent-target", "%1"]), [
		"diff",
		"--agent-target",
		"%1",
	]);
	assert.deepEqual(withAgentArgs(mux, ["thread", "list", "--json"]), ["thread", "list", "--json"]);
	assert.deepEqual(withAgentArgs(mux, ["--vcs", "git", "review", "list"]), [
		"--vcs",
		"git",
		"review",
		"list",
	]);
});

test("resolveInPlaceTarget selects pi:direct:<file> when persisted and falls back to pi:new otherwise", () => {
	assert.deepEqual(resolveInPlaceTarget(undefined), { target: "pi:new" });

	const dir = mkdtempSync(join(tmpdir(), "lumiere-pi-ext-"));
	try {
		const missing = join(dir, "missing.jsonl");
		assert.deepEqual(resolveInPlaceTarget(missing), { target: "pi:new" });

		const existing = join(dir, "session.jsonl");
		writeFileSync(existing, '{"type":"session","id":"s1"}\n');
		const resolved = resolveInPlaceTarget(existing);
		assert.equal(resolved.target, `pi:direct:${existing}`);
		assert.ok(resolved.snapshot);
		assert.ok(resolved.snapshot.size > 0);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("/lumiere refuses to launch in-place while Pi is mid-turn", async () => {
	let commandHandler: ((args: string, ctx: ExtensionCommandContext) => Promise<void>) | undefined;
	const fakePi = {
		on() {},
		registerTool() {},
		registerMessageRenderer() {},
		registerCommand(
			name: string,
			spec: { handler: (args: string, ctx: ExtensionCommandContext) => Promise<void> },
		) {
			if (name === "lumiere") commandHandler = spec.handler;
		},
		async exec(command: string, args: string[]) {
			const lumiereBin = process.env.LUMIERE_BIN ?? "lumiere";
			if (command === "sh" && args[1]?.includes("command -v") && args[2] === lumiereBin) {
				return { code: 0, stdout: `${lumiereBin}\n`, stderr: "", killed: false };
			}
			return { code: 1, stdout: "", stderr: "", killed: false };
		},
	} as unknown as ExtensionAPI;

	registerExtension(fakePi);
	assert.ok(commandHandler);

	let customCalled = false;
	const notifications: Array<{ message: string; level: string | undefined }> = [];
	const fakeCtx = {
		mode: "tui",
		cwd: "/work/repo",
		isIdle: () => false,
		sessionManager: { getSessionFile: () => undefined },
		ui: {
			notify(message: string, level?: string) {
				notifications.push({ message, level });
			},
			async custom() {
				customCalled = true;
				return undefined;
			},
		},
	} as unknown as ExtensionCommandContext;

	await commandHandler("", fakeCtx);
	assert.equal(customCalled, false);
	assert.equal(notifications.length, 1);
	assert.equal(notifications[0]?.level, "warning");
	assert.match(notifications[0]?.message ?? "", /current turn to finish/i);
});

test("/lumiere direct in-place preserves active tree leaf, restores tools, and reports crash via replacement ctx", async () => {
	const dir = mkdtempSync(join(tmpdir(), "lumiere-direct-test-"));
	const savedLumiereBin = process.env.LUMIERE_BIN;
	try {
		const sessionFile = join(dir, "session.jsonl");
		const entries: Array<{ id: string; parentId: string | null; type: string; customType?: string }> = [
			{ id: "e1", parentId: null, type: "message" },
			{ id: "e2", parentId: "e1", type: "message" },
		];
		writeFileSync(
			sessionFile,
			[
				JSON.stringify({ type: "session", version: 3, id: "s1", cwd: dir }),
				...entries.map((entry) => JSON.stringify(entry)),
			].join("\n") + "\n",
		);

		// Fake lumiere script: verify the active tree leaf was persisted before launch,
		// record any forwarded tool restriction flags, append a review turn, emit stderr, and exit 1.
		const observedBeforeSpawnPath = join(dir, "observed-last-entry.json");
		const observedToolFlagsPath = join(dir, "observed-tool-flags.txt");
		const fakeLumiere = join(dir, "fake-lumiere.mjs");
		writeFileSync(
			fakeLumiere,
			[
				"#!/usr/bin/env node",
				'import { appendFileSync, readFileSync, writeFileSync } from "node:fs";',
				"const targetIdx = process.argv.indexOf('--agent-target');",
				"const target = targetIdx >= 0 ? process.argv[targetIdx + 1] : '';",
				"const file = target.replace(/^pi:direct:/, '');",
				'const lines = readFileSync(file, "utf8").trim().split("\\n");',
				`writeFileSync(${JSON.stringify(observedBeforeSpawnPath)}, lines[lines.length - 1]);`,
				`writeFileSync(${JSON.stringify(observedToolFlagsPath)}, process.env.LUMIERE_PI_DIRECT_TOOL_FLAGS ?? "");`,
				'appendFileSync(file, JSON.stringify({ id: "e4", parentId: "e3", type: "message" }) + "\\n");',
				'process.stderr.write("fatal review error\\n");',
				"process.exit(1);",
			].join("\n"),
		);
		chmodSync(fakeLumiere, 0o755);
		process.env.LUMIERE_BIN = fakeLumiere;

		let leafId: string | null = "e1"; // Navigated back from e2 without summary.
		const originalTools = ["read", "bash", "edit", "write", "lumiere_reply"];
		let commandHandler: ((args: string, ctx: ExtensionCommandContext) => Promise<void>) | undefined;

		const fakePi = {
			on() {},
			registerTool() {},
			registerMessageRenderer() {},
			registerCommand(
				name: string,
				spec: { handler: (args: string, ctx: ExtensionCommandContext) => Promise<void> },
			) {
				if (name === "lumiere") commandHandler = spec.handler;
			},
			getActiveTools: () => [...originalTools],
			setActiveTools() {},
			appendEntry(customType: string, data: unknown) {
				const next = { id: "e3", parentId: leafId, type: "custom", customType, data };
				entries.push(next);
				leafId = next.id;
				appendFileSync(sessionFile, `${JSON.stringify(next)}\n`);
			},
			async exec(command: string, args: string[]) {
				if (command === "sh" && args[1]?.includes("command -v") && args[2] === fakeLumiere) {
					return { code: 0, stdout: `${fakeLumiere}\n`, stderr: "", killed: false };
				}
				return { code: 1, stdout: "", stderr: "", killed: false };
			},
		} as unknown as ExtensionAPI;

		registerExtension(fakePi);
		assert.ok(commandHandler);

		let oldCtxStale = false;
		const oldNotifications: Array<{ message: string; level: string | undefined }> = [];
		const freshNotifications: Array<{ message: string; level: string | undefined }> = [];
		let restoredTools: string[] | undefined;
		const persistedBranch: Array<Record<string, unknown>> = [
			{ type: "message", message: { role: "system", toolsRemoved: [{ name: "bash" }] } },
		];
		const allInteractiveTools = ["read", "grep", "find", "ls", "bash", "edit", "write", "lumiere_reply"].map(
			(name) => ({ name }),
		);

		const rawOldUi = {
			notify(message: string, level?: string) {
				oldNotifications.push({ message, level });
			},
			async custom<T>(
				factory: (
					tui: { stop(): void; start(): void; requestRender(force?: boolean): void },
					theme: unknown,
					keybindings: unknown,
					done: (value: T) => void,
				) => unknown,
			): Promise<T> {
				let resolved!: T;
				factory(
					{ stop() {}, start() {}, requestRender() {} },
					{},
					{},
					(value) => {
						resolved = value;
					},
				);
				return resolved;
			},
		};

		const fakeCtx = {
			mode: "tui",
			cwd: dir,
			isIdle: () => true,
			get ui() {
				if (oldCtxStale) {
					throw new Error("stale extension ctx");
				}
				return rawOldUi;
			},
			sessionManager: {
				getSessionFile: () => sessionFile,
				getEntries: () => entries,
				getLeafId: () => leafId,
			},
			async switchSession(
				targetPath: string,
				options?: { withSession?: (freshCtx: ExtensionCommandContext) => Promise<void> },
			) {
				assert.equal(targetPath, sessionFile);
				// Invalidate old ctx just like Pi's AgentSessionRuntime.switchSession.
				oldCtxStale = true;

				// Simulate the replacement runtime loading with read-only tools from the transcript
				// and firing session_start on a freshly registered extension instance.
				let replacementTools = ["read", "grep", "find", "ls", "lumiere_reply", "lumiere_thread_show"];
				const sessionStartHandlers: Array<(event: unknown, ctx: unknown) => void> = [];
				const replacementPi = {
					on(event: string, handler: (event: unknown, ctx: unknown) => void) {
						if (event === "session_start") sessionStartHandlers.push(handler);
					},
					registerTool() {},
					registerMessageRenderer() {},
					registerCommand() {},
					getActiveTools: () => [...replacementTools],
					getAllTools: () => allInteractiveTools,
					setActiveTools(nextTools: string[]) {
						replacementTools = [...nextTools];
						restoredTools = [...nextTools];
					},
					appendEntry(customType: string, data: unknown) {
						persistedBranch.push({ type: "custom", customType, data });
					},
				} as unknown as ExtensionAPI;

				registerExtension(replacementPi);
				const freshCtx = {
					mode: "tui",
					sessionManager: { getSessionFile: () => sessionFile, getBranch: () => persistedBranch },
					ui: {
						notify(message: string, level?: string) {
							freshNotifications.push({ message, level });
						},
					},
				} as unknown as ExtensionCommandContext;
				for (const handler of sessionStartHandlers) {
					handler({ type: "session_start", reason: "resume" }, freshCtx);
				}
				await options?.withSession?.(freshCtx);
				return { cancelled: false };
			},
		} as unknown as ExtensionCommandContext;

		await commandHandler("", fakeCtx);

		// 1. Selected /tree leaf ("e1") was persisted as a non-message child before spawning lumiere.
		const observedLast = JSON.parse(readFileSync(observedBeforeSpawnPath, "utf8")) as {
			type: string;
			parentId: string | null;
		};
		assert.equal(observedLast.type, "custom");
		assert.equal(observedLast.parentId, "e1");

		// 2. Caller's interactive tools were restored on the replacement session.
		assert.deepEqual(restoredTools, originalTools);

		// 3. Failure notification went through the replacement ctx, never touching stale old ctx.
		assert.equal(oldNotifications.length, 0);
		assert.equal(freshNotifications.length, 1);
		assert.equal(freshNotifications[0]?.level, "error");
		assert.match(freshNotifications[0]?.message ?? "", /status 1.*fatal review error/);

		// 4. Resuming again before any new turn restores original tools for default-tool launches
		// (both TUI and direct auto RPC), respects CLI tool restrictions even when built-ins remain
		// registered in getAllTools(), and yields once a subsequent system message supersedes it.
		const runResume = (
			active: string[],
			available: Array<{ name: string }>,
			branch: Array<Record<string, unknown>>,
			options: { mode?: "tui" | "rpc"; argv?: string[] } = {},
		) => {
			const savedArgv = process.argv;
			process.argv = ["node", "pi", ...(options.argv ?? [])];
			try {
				let updated: string[] | undefined;
				const handlers: Array<(event: unknown, ctx: unknown) => void> = [];
				registerExtension({
					on(event: string, handler: (event: unknown, ctx: unknown) => void) {
						if (event === "session_start") handlers.push(handler);
					},
					registerTool() {},
					registerMessageRenderer() {},
					registerCommand() {},
					getActiveTools: () => [...active],
					getAllTools: () => available,
					setActiveTools(nextTools: string[]) {
						updated = [...nextTools];
					},
				} as unknown as ExtensionAPI);
				const resumeCtx = {
					mode: options.mode ?? "tui",
					sessionManager: { getSessionFile: () => sessionFile, getBranch: () => branch },
				} as unknown as ExtensionCommandContext;
				for (const handler of handlers) {
					handler({ type: "session_start", reason: "resume" }, resumeCtx);
				}
				return updated;
			} finally {
				process.argv = savedArgv;
			}
		};

		// Default interactive resume restores coding tools.
		assert.deepEqual(
			runResume(
				["read", "grep", "find", "ls", "lumiere_reply", "lumiere_thread_show"],
				allInteractiveTools,
				persistedBranch,
			),
			originalTools,
		);
		// Explicit --no-builtin-tools keeps disabled built-ins inactive even though getAllTools() lists them.
		assert.equal(
			runResume(["lumiere_reply"], allInteractiveTools, persistedBranch, {
				argv: ["--no-builtin-tools", "--session", sessionFile],
			}),
			undefined,
		);
		// Modifier --tools -write restores coding tools except the explicitly removed write tool.
		assert.deepEqual(
			runResume(
				["read", "grep", "find", "ls", "lumiere_reply"],
				allInteractiveTools,
				persistedBranch,
				{ argv: ["--tools", "-write", "--session", sessionFile] },
			),
			["read", "bash", "edit", "lumiere_reply"],
		);
		// Direct auto RPC immediately after read-only (no intervening turn) regains coding tools.
		assert.deepEqual(
			runResume(
				["read", "grep", "find", "ls", "lumiere_reply", "lumiere_thread_show"],
				allInteractiveTools,
				persistedBranch,
				{ mode: "rpc", argv: ["--mode", "rpc", "--session", sessionFile] },
			),
			originalTools,
		);
		// Explicit read-only RPC (--tools allowlist) stays restricted.
		assert.equal(
			runResume(
				["read", "grep", "find", "ls", "lumiere_reply", "lumiere_thread_show"],
				allInteractiveTools,
				persistedBranch,
				{
					mode: "rpc",
					argv: ["--mode", "rpc", "--session", sessionFile, "--tools", "read,grep,find,ls,lumiere_reply,lumiere_thread_show"],
				},
			),
			undefined,
		);
		// Subsequent system message supersedes the restore marker.
		assert.equal(
			runResume(
				["read", "grep"],
				allInteractiveTools,
				[...persistedBranch, { type: "message", message: { role: "system", toolsAdded: [] } }],
			),
			undefined,
		);

		// 5. Explicit --tools allowlist on the outer Pi masks toolsRemoved in-memory during reload,
		// yet the restore entry is still persisted so a later default resume recovers coding tools.
		const allowlistBranch: Array<Record<string, unknown>> = [
			{ type: "message", message: { role: "system", toolsRemoved: [{ name: "bash" }] } },
		];
		const allowlistCtx = {
			mode: "tui",
			cwd: dir,
			isIdle: () => true,
			ui: rawOldUi,
			sessionManager: {
				getSessionFile: () => sessionFile,
				getEntries: () => entries,
				getLeafId: () => leafId,
			},
			async switchSession(targetPath: string) {
				assert.equal(targetPath, sessionFile);
				const handlers: Array<(event: unknown, ctx: unknown) => void> = [];
				registerExtension({
					on(event: string, handler: (event: unknown, ctx: unknown) => void) {
						if (event === "session_start") handlers.push(handler);
					},
					registerTool() {},
					registerMessageRenderer() {},
					registerCommand() {},
					// Already matches originalTools because outer Pi had explicit --tools allowlist.
					getActiveTools: () => [...originalTools],
					getAllTools: () => allInteractiveTools,
					setActiveTools() {},
					appendEntry(customType: string, data: unknown) {
						allowlistBranch.push({ type: "custom", customType, data });
					},
				} as unknown as ExtensionAPI);
				const freshCtx = {
					mode: "tui",
					sessionManager: { getSessionFile: () => sessionFile, getBranch: () => allowlistBranch },
				} as unknown as ExtensionCommandContext;
				for (const handler of handlers) {
					handler({ type: "session_start", reason: "resume" }, freshCtx);
				}
				return { cancelled: false };
			},
		} as unknown as ExtensionCommandContext;

		const savedOuterArgv = process.argv;
		process.argv = ["node", "pi", "--no-builtin-tools", "--exclude-tools", "bash"];
		try {
			await commandHandler("", allowlistCtx);
		} finally {
			process.argv = savedOuterArgv;
		}
		assert.deepEqual(JSON.parse(readFileSync(observedToolFlagsPath, "utf8")), [
			"--no-builtin-tools",
			"--exclude-tools",
			"bash",
		]);
		assert.deepEqual(
			runResume(
				["read", "grep", "find", "ls", "lumiere_reply", "lumiere_thread_show"],
				allInteractiveTools,
				allowlistBranch,
			),
			originalTools,
		);
	} finally {
		if (savedLumiereBin === undefined) {
			delete process.env.LUMIERE_BIN;
		} else {
			process.env.LUMIERE_BIN = savedLumiereBin;
		}
		rmSync(dir, { recursive: true, force: true });
	}
});

test("read-only Pi shim avoids duplicate lumiere_reply with installed extension and provides fallback standalone", async () => {
	const testDir = dirname(fileURLToPath(import.meta.url));
	const shimUrl = pathToFileURL(resolve(testDir, "..", "src", "review", "agent", "pi_readonly_shim.mjs")).href;
	const { default: registerReadOnlyShim } = (await import(shimUrl)) as {
		default: (pi: ExtensionAPI) => void;
	};

	const loadExtensions = (loaders: Array<{ id: string; load: (pi: ExtensionAPI) => void }>) => {
		const perExtLoadTools = new Map<string, Set<string>>();
		const allTools = new Map<string, { owner: string; definition: { name: string } }>();
		const sessionStartHandlers: Array<(event: unknown, ctx: unknown) => void> = [];

		for (const { id, load } of loaders) {
			const loadTools = new Set<string>();
			perExtLoadTools.set(id, loadTools);
			let loading = true;
			const pi = {
				on(event: string, handler: (event: unknown, ctx: unknown) => void) {
					if (event === "session_start") sessionStartHandlers.push(handler);
				},
				registerTool(tool: { name: string }) {
					if (loading) {
						loadTools.add(tool.name);
					}
					allTools.set(tool.name, { owner: id, definition: tool });
				},
				registerMessageRenderer() {},
				registerCommand() {},
				getAllTools: () => Array.from(allTools.keys(), (name) => ({ name })),
				getActiveTools: () => Array.from(allTools.keys()),
			} as unknown as ExtensionAPI;
			load(pi);
			loading = false;
		}

		// Mirror Pi's detectExtensionConflicts() across load-time tool registrations.
		const owners = new Map<string, string>();
		const conflicts: string[] = [];
		for (const [extId, tools] of perExtLoadTools) {
			for (const name of tools) {
				const existing = owners.get(name);
				if (existing && existing !== extId) {
					conflicts.push(`${name}: ${existing} vs ${extId}`);
				} else {
					owners.set(name, extId);
				}
			}
		}

		const startCtx = {
			mode: "rpc",
			sessionManager: { getSessionFile: () => undefined, getBranch: () => [] },
		};
		for (const handler of sessionStartHandlers) {
			handler({ type: "session_start", reason: "startup" }, startCtx);
		}
		return { conflicts, allTools };
	};

	// With @aduverger/pi-lumiere installed: zero load-time conflict, installed extension keeps
	// lumiere_reply ownership, and shim provides lumiere_thread_show.
	const withInstalled = loadExtensions([
		{ id: "pi-lumiere", load: registerExtension },
		{ id: "readonly-shim", load: registerReadOnlyShim },
	]);
	assert.deepEqual(withInstalled.conflicts, []);
	assert.equal(withInstalled.allTools.get("lumiere_reply")?.owner, "pi-lumiere");
	assert.equal(withInstalled.allTools.get("lumiere_thread_show")?.owner, "readonly-shim");

	// Standalone (shim only): both lumiere_reply and lumiere_thread_show are registered.
	const standalone = loadExtensions([{ id: "readonly-shim", load: registerReadOnlyShim }]);
	assert.deepEqual(standalone.conflicts, []);
	assert.equal(standalone.allTools.get("lumiere_reply")?.owner, "readonly-shim");
	assert.equal(standalone.allTools.get("lumiere_thread_show")?.owner, "readonly-shim");
});
