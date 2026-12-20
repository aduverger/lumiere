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

	// Also refuses to launch in-place when an inline --api-key was supplied to Pi.
	const savedArgv = process.argv;
	process.argv = ["node", "pi", "--api-key", "sk-inline-secret"];
	try {
		const idleCtx = { ...fakeCtx, isIdle: () => true } as unknown as ExtensionCommandContext;
		await commandHandler("", idleCtx);
	} finally {
		process.argv = savedArgv;
	}
	assert.equal(customCalled, false);
	assert.equal(notifications.length, 2);
	assert.equal(notifications[1]?.level, "warning");
	assert.match(notifications[1]?.message ?? "", /--api-key/);
});

test("/lumiere direct in-place preserves active tree leaf, forwards caller flags, and reports crash via replacement ctx", async () => {
	const dir = mkdtempSync(join(tmpdir(), "lumiere-direct-test-"));
	const savedLumiereBin = process.env.LUMIERE_BIN;
	const savedAgentDir = process.env.PI_CODING_AGENT_DIR;
	const savedArgv = process.argv;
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

		const observedBeforeSpawnPath = join(dir, "observed-last-entry.json");
		const observedFlagsPath = join(dir, "observed-caller-flags.txt");
		const observedSessionDirPath = join(dir, "observed-session-dir.txt");
		const observedAgentDirPath = join(dir, "observed-agent-dir.txt");
		const fakeLumiere = join(dir, "fake-lumiere.mjs");
		writeFileSync(
			fakeLumiere,
			[
				"#!/usr/bin/env node",
				'import { appendFileSync, readFileSync, writeFileSync } from "node:fs";',
				"const targetIdx = process.argv.indexOf('--agent-target');",
				"const target = targetIdx >= 0 ? process.argv[targetIdx + 1] : '';",
				`writeFileSync(${JSON.stringify(observedFlagsPath)}, process.env.LUMIERE_PI_CALLER_FLAGS ?? "");`,
				`writeFileSync(${JSON.stringify(observedSessionDirPath)}, process.env.PI_CODING_AGENT_SESSION_DIR ?? "");`,
				`writeFileSync(${JSON.stringify(observedAgentDirPath)}, process.env.PI_CODING_AGENT_DIR ?? "");`,
				"if (target.startsWith('pi:direct:')) {",
				"  const file = target.slice('pi:direct:'.length);",
				'  const lines = readFileSync(file, "utf8").trim().split("\\n");',
				`  writeFileSync(${JSON.stringify(observedBeforeSpawnPath)}, lines[lines.length - 1]);`,
				'  appendFileSync(file, JSON.stringify({ id: "e4", parentId: "e3", type: "message" }) + "\\n");',
				"}",
				'if (process.argv.includes("--exit-zero")) process.exit(0);',
				'process.stderr.write("fatal review error\\n");',
				"process.exit(1);",
			].join("\n"),
		);
		chmodSync(fakeLumiere, 0o755);
		process.env.LUMIERE_BIN = fakeLumiere;
		process.env.PI_CODING_AGENT_DIR = ".pi-profile";

		let leafId: string | null = "e1"; // Navigated back from e2 without summary.
		let activeTools: string[] = [];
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
			getActiveTools: () => [...activeTools],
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

		const customSessionDir = join(dir, "custom-sessions");
		process.argv = [
			"node",
			"pi",
			"-ne",
			"-nc",
			"-ns",
			"--no-mcp",
			"--session-dir",
			"./custom-sessions",
			"--tools",
			"",
			"--exclude-tools",
			"bash",
		];
		const fakeCtx = {
			mode: "tui",
			cwd: dir,
			isIdle: () => true,
			isProjectTrusted: () => false,
			model: { provider: "local", id: "qwen-3" },
			get ui() {
				if (oldCtxStale) {
					throw new Error("stale extension ctx");
				}
				return rawOldUi;
			},
			sessionManager: {
				// Use relative paths to verify resolution against ctx.cwd before changing cwd to repo root.
				getSessionFile: () => "./session.jsonl",
				getSessionDir: () => "./custom-sessions",
				getEntries: () => entries,
				getLeafId: () => leafId,
			},
			async switchSession(
				targetPath: string,
				options?: { withSession?: (freshCtx: ExtensionCommandContext) => Promise<void> },
			) {
				assert.equal(targetPath, sessionFile);
				oldCtxStale = true;
				const freshCtx = {
					ui: {
						notify(message: string, level?: string) {
							freshNotifications.push({ message, level });
						},
					},
				} as unknown as ExtensionCommandContext;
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

		// 2. Denied project trust, active model, -ne/-nc/-ns, --no-mcp, empty --tools, merged
		// --exclude-tools (including inactive read-only file tools), and resolved absolute
		// --session-dir + PI_CODING_AGENT_DIR were forwarded.
		assert.deepEqual(JSON.parse(readFileSync(observedFlagsPath, "utf8")), [
			"--no-approve",
			"--provider",
			"local",
			"--model",
			"qwen-3",
			"--no-extensions",
			"--no-context-files",
			"--no-skills",
			"--no-mcp",
			"--tools",
			"",
			"--exclude-tools",
			"bash,read,grep,find,ls",
		]);
		assert.equal(readFileSync(observedSessionDirPath, "utf8"), customSessionDir);
		assert.equal(readFileSync(observedAgentDirPath, "utf8"), resolve(process.cwd(), ".pi-profile"));

		// 3. Failure notification went through the replacement ctx, never touching stale old ctx.
		assert.equal(oldNotifications.length, 0);
		assert.equal(freshNotifications.length, 1);
		assert.equal(freshNotifications[0]?.level, "error");
		assert.match(freshNotifications[0]?.message ?? "", /status 1.*fatal review error/);

		// 4. Unpersisted ephemeral fallback (`pi --no-session`) forwards model & --no-session without switching sessions,
		// does not add --exclude-tools for unrestricted callers, and resolves relative sessionDir from env/settings.
		activeTools = ["read", "bash", "edit", "write", "lumiere_reply"];
		process.argv = ["node", "pi", "--no-session", "--no-mcp"];
		let switchedForNew = false;
		const newSessionCtx = {
			mode: "tui",
			cwd: dir,
			isIdle: () => true,
			isProjectTrusted: () => false,
			model: { provider: "local", id: "qwen-3" },
			ui: rawOldUi,
			sessionManager: {
				getSessionFile: () => undefined,
				getSessionDir: () => "./env-sessions",
				getEntries: () => [],
				getLeafId: () => null,
			},
			async switchSession() {
				switchedForNew = true;
				return { cancelled: false };
			},
		} as unknown as ExtensionCommandContext;
		await commandHandler("", newSessionCtx);
		assert.equal(switchedForNew, false);
		assert.equal(readFileSync(observedSessionDirPath, "utf8"), join(dir, "env-sessions"));
		assert.deepEqual(JSON.parse(readFileSync(observedFlagsPath, "utf8")), [
			"--no-approve",
			"--provider",
			"local",
			"--model",
			"qwen-3",
			"--no-session",
			"--no-mcp",
		]);

		// 5. Cancelled switchSession after a successful direct write warns on the still-valid original ctx.
		const cancelNotifications: Array<{ message: string; level: string | undefined }> = [];
		const cancelledCtx = {
			mode: "tui",
			cwd: dir,
			isIdle: () => true,
			isProjectTrusted: () => true,
			ui: {
				...rawOldUi,
				notify(message: string, level?: string) {
					cancelNotifications.push({ message, level });
				},
			},
			sessionManager: {
				getSessionFile: () => sessionFile,
				getSessionDir: () => dir,
				getEntries: () => entries,
				getLeafId: () => leafId,
			},
			async switchSession() {
				return { cancelled: true };
			},
		} as unknown as ExtensionCommandContext;
		await commandHandler("diff --exit-zero", cancelledCtx);
		assert.equal(cancelNotifications.length, 1);
		assert.equal(cancelNotifications[0]?.level, "warning");
		assert.match(cancelNotifications[0]?.message ?? "", /\/resume/);
	} finally {
		process.argv = savedArgv;
		if (savedAgentDir === undefined) {
			delete process.env.PI_CODING_AGENT_DIR;
		} else {
			process.env.PI_CODING_AGENT_DIR = savedAgentDir;
		}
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
