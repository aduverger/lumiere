import assert from "node:assert/strict";
import test from "node:test";
import { DEFAULT_REVIEW_ARGS, splitShellArgs, withAgentArgs } from "./index.ts";

test("DEFAULT_REVIEW_ARGS uses VCS-agnostic working-tree diff with watch mode", () => {
	assert.deepEqual(DEFAULT_REVIEW_ARGS, ["diff", "--watch"]);
});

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
		"none",
	]);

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
