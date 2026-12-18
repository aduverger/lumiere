import assert from "node:assert/strict";
import test from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { detectMux } from "./mux.ts";

const MUX_ENV_KEYS = [
	"HC_TERMINAL_ID",
	"HERDR_ENV",
	"HERDR_PANE_ID",
	"HERDR_BIN_PATH",
	"ZELLIJ",
	"ZELLIJ_SESSION_NAME",
	"ZELLIJ_PANE_ID",
	"TMUX",
	"TMUX_PANE",
	"CMUX_SURFACE_ID",
	"REX_SESSION",
	"REX_BLOCK",
	"KITTY_LISTEN_ON",
	"KITTY_WINDOW_ID",
	"ITERM_SESSION_ID",
	"TERM_PROGRAM",
	"EDITOR",
] as const;

async function withEnv(
	overrides: Partial<Record<(typeof MUX_ENV_KEYS)[number], string>>,
	fn: () => Promise<void>,
): Promise<void> {
	const saved = new Map<string, string | undefined>();
	for (const key of MUX_ENV_KEYS) {
		saved.set(key, process.env[key]);
		delete process.env[key];
	}
	for (const [key, value] of Object.entries(overrides)) {
		if (value !== undefined) {
			process.env[key] = value;
		}
	}
	try {
		await fn();
	} finally {
		for (const [key, value] of saved) {
			if (value === undefined) {
				delete process.env[key];
			} else {
				process.env[key] = value;
			}
		}
	}
}

function makeFakePi() {
	const calls: Array<{ command: string; args: string[] }> = [];
	const pi = {
		async exec(command: string, args: string[]) {
			calls.push({ command, args });
			return { code: 0, stdout: "", stderr: "", killed: false };
		},
	} as unknown as ExtensionAPI;
	return { pi, calls };
}

function flagValue(args: readonly string[], flag: string): string | undefined {
	const index = args.indexOf(flag);
	return index >= 0 ? args[index + 1] : undefined;
}

test("detectMux handles Rex 1.0+ without REX_SESSION, legacy REX_SESSION, and missing REX_BLOCK", async () => {
	const session = "session:01a25268-b9cd-703a-8424-5d6450820f68";
	const block = "block:01a286d1-1cb6-748a-9a30-fcfdbd5e401b";
	const splitContext = (pi: ExtensionAPI, reviewArgs: string[]) => ({
		pi,
		lumiereBin: "lumiere",
		cwd: "/work/repo",
		reviewArgs,
		tempDir: "/tmp/lumiere-test",
		annotationsPath: "/tmp/lumiere-test/annotations.md",
		errorsPath: "/tmp/lumiere-test/errors.txt",
	});

	// Rex 1.0+: REX_BLOCK alone is sufficient; rex split omits -s.
	await withEnv({ TERM_PROGRAM: "rex", REX_BLOCK: block, EDITOR: "hx" }, async () => {
		const { pi, calls } = makeFakePi();
		const mux = await detectMux(pi);
		assert.ok(mux);
		assert.equal(mux.name, "rex");
		assert.equal(mux.target, block);

		const run = await mux.runSplit(
			splitContext(pi, ["diff", "--watch", "--agent-host", "rex", "--agent-target", block]),
		);
		assert.deepEqual(run, { status: 0, error: "" });

		const splitCall = calls.find((call) => call.command === "rex");
		assert.ok(splitCall);
		assert.equal(splitCall.args[0], "split");
		assert.equal(flagValue(splitCall.args, "-s"), undefined);
		assert.equal(flagValue(splitCall.args, "-b"), block);
	});

	// Legacy Rex: REX_SESSION is still forwarded with -s when present.
	await withEnv({ TERM_PROGRAM: "rex", REX_SESSION: session, REX_BLOCK: block }, async () => {
		const { pi, calls } = makeFakePi();
		const mux = await detectMux(pi);
		assert.ok(mux);
		await mux.runSplit(splitContext(pi, ["diff", "--watch"]));

		const splitCall = calls.find((call) => call.command === "rex");
		assert.ok(splitCall);
		assert.equal(splitCall.args[0], "split");
		assert.equal(flagValue(splitCall.args, "-s"), session);
		assert.equal(flagValue(splitCall.args, "-b"), block);
	});

	// Missing REX_BLOCK: Rex is not detected even if REX_SESSION is set.
	await withEnv({ TERM_PROGRAM: "rex", REX_SESSION: session }, async () => {
		const { pi } = makeFakePi();
		assert.equal(await detectMux(pi), undefined);
	});
});
