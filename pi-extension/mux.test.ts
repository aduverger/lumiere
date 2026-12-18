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
	overrides: Partial<Record<(typeof MUX_ENV_KEYS)[number], string | undefined>>,
	fn: () => Promise<void>,
): Promise<void> {
	const saved = new Map<string, string | undefined>();
	for (const key of MUX_ENV_KEYS) {
		saved.set(key, process.env[key]);
		delete process.env[key];
	}
	for (const [key, value] of Object.entries(overrides)) {
		if (value === undefined) {
			delete process.env[key];
		} else {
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

function makeFakePi(onExec?: (command: string, args: string[]) => { code: number; stdout?: string; stderr?: string }) {
	const calls: Array<{ command: string; args: string[] }> = [];
	const pi = {
		async exec(command: string, args: string[]) {
			calls.push({ command, args });
			if (onExec) {
				const res = onExec(command, args);
				return { code: res.code, stdout: res.stdout ?? "", stderr: res.stderr ?? "", killed: false };
			}
			return { code: 0, stdout: "", stderr: "", killed: false };
		},
	} as unknown as ExtensionAPI;
	return { pi, calls };
}

test("detectMux detects Rex 1.0+ from REX_BLOCK without REX_SESSION and splits without -s", async () => {
	const block = "block:01a286d1-1cb6-748a-9a30-fcfdbd5e401b";
	await withEnv({ TERM_PROGRAM: "rex", REX_BLOCK: block, EDITOR: "hx" }, async () => {
		const { pi, calls } = makeFakePi();
		const mux = await detectMux(pi);
		assert.ok(mux);
		assert.equal(mux.name, "rex");
		assert.equal(mux.target, block);

		const run = await mux.runSplit({
			pi,
			lumiereBin: "lumiere",
			cwd: "/work/repo",
			reviewArgs: ["diff", "--watch", "--agent-host", "rex", "--agent-target", block],
			tempDir: "/tmp/lumiere-test",
			annotationsPath: "/tmp/lumiere-test/annotations.md",
			errorsPath: "/tmp/lumiere-test/errors.txt",
		});
		assert.deepEqual(run, { status: 0, error: "" });

		const splitCall = calls.find((call) => call.command === "rex");
		assert.ok(splitCall);
		assert.equal(splitCall.args.includes("-s"), false);
		assert.deepEqual(splitCall.args.slice(0, 3), ["split", "-b", block]);
		const shIndex = splitCall.args.indexOf("sh");
		assert.ok(shIndex >= 0);
		assert.match(splitCall.args[shIndex + 2] ?? "", /exec "\$@"/);
	});
});

test("detectMux forwards -s when legacy REX_SESSION is set and requires REX_BLOCK", async () => {
	const session = "session:01a25268-b9cd-703a-8424-5d6450820f68";
	const block = "block:01a286d1-1cb6-748a-9a30-fcfdbd5e401b";
	await withEnv({ TERM_PROGRAM: "rex", REX_SESSION: session, REX_BLOCK: block }, async () => {
		const { pi, calls } = makeFakePi();
		const mux = await detectMux(pi);
		assert.ok(mux);
		await mux.runSplit({
			pi,
			lumiereBin: "lumiere",
			cwd: "/work/repo",
			reviewArgs: ["diff", "--watch"],
			tempDir: "/tmp/lumiere-test",
			annotationsPath: "/tmp/lumiere-test/annotations.md",
			errorsPath: "/tmp/lumiere-test/errors.txt",
		});
		const splitCall = calls.find((call) => call.command === "rex");
		assert.ok(splitCall);
		assert.deepEqual(splitCall.args.slice(0, 5), ["split", "-s", session, "-b", block]);
	});

	await withEnv({ TERM_PROGRAM: "rex", REX_SESSION: session }, async () => {
		const { pi } = makeFakePi();
		const mux = await detectMux(pi);
		assert.equal(mux, undefined);
	});
});
