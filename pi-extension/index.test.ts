import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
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
