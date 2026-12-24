import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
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
	"SEANCE_SOCKET_PATH",
	"SEANCE_SURFACE_ID",
	"SEANCE_PANEL_ID",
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
		errorsPath: "/tmp/lumiere-test/errors.txt",
	});

	// Rex 1.0+: REX_BLOCK alone is sufficient; rex split omits -s and redirects only stderr.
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
		const cmdIndex = splitCall.args.lastIndexOf("-c");
		const shellCommand = splitCall.args[cmdIndex + 1] ?? "";
		assert.match(shellCommand, /exec "\$@" 2> "\$0"/);
		assert.doesNotMatch(shellCommand, /exec "\$@" >/);
		assert.equal(splitCall.args[cmdIndex + 2], "/tmp/lumiere-test/errors.txt");
		assert.equal(splitCall.args[cmdIndex + 3], "lumiere");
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

test("detectMux handles Seance socket liveness, split launch, and orphan cleanup on error", async () => {
	const tempDir = mkdtempSync(join(tmpdir(), "lumiere-seance-test-"));
	const socketPath = join(tempDir, "seance.sock");
	const focused: number[] = [];
	let newPanePolls = 0;

	const server = createServer((conn) => {
		let buf = "";
		conn.on("data", (chunk) => {
			buf += chunk.toString("utf8");
			const nl = buf.indexOf("\n");
			if (nl < 0) return;
			const req = JSON.parse(buf.slice(0, nl)) as { id: string; method: string; params?: { surface_id?: number } };
			const sid = req.params?.surface_id;
			const reply = (payload: Record<string, unknown>) => conn.end(`${JSON.stringify({ id: req.id, ...payload })}\n`);
			if (req.method === "surface.health" && (sid === 7 || sid === 9)) {
				const alive = sid === 7 || ++newPanePolls >= 2;
				reply({ ok: true, result: { alive } });
			} else if (req.method === "surface.focus" && sid !== undefined) {
				focused.push(sid);
				reply({ ok: true, result: {} });
			} else {
				reply({ ok: false, error: { message: "not found" } });
			}
		});
	});

	await new Promise<void>((resolve) => server.listen(socketPath, resolve));
	try {
		for (const env of [
			{ SEANCE_SOCKET_PATH: join(tempDir, "missing.sock"), SEANCE_SURFACE_ID: "7" },
			{ SEANCE_SOCKET_PATH: socketPath, SEANCE_SURFACE_ID: "0" },
		]) {
			await withEnv(env, async () => {
				assert.equal(await detectMux(makeFakePi().pi), undefined);
			});
		}

		await withEnv(
			{ SEANCE_SOCKET_PATH: socketPath, SEANCE_SURFACE_ID: "", SEANCE_PANEL_ID: "7" },
			async () => {
				const statusPath = join(tempDir, "status");
				const calls: string[][] = [];
				let failSend = false;
				const pi = {
					async exec(command: string, args: string[]) {
						calls.push([command, ...args]);
						if (command === "seance" && args.includes("split")) {
							return { code: 0, stdout: '{"surface_id":9}', stderr: "", killed: false };
						}
						if (command === "seance" && args.includes("send")) {
							if (failSend) return { code: 1, stdout: "", stderr: "send failed", killed: false };
							writeFileSync(statusPath, "0");
						}
						return { code: 0, stdout: "", stderr: "", killed: false };
					},
				} as unknown as ExtensionAPI;

				const mux = await detectMux(pi);
				assert.ok(mux);
				assert.deepEqual([mux.name, mux.target], ["seance", "7"]);

				const ctx = {
					pi,
					lumiereBin: "lumiere",
					cwd: "/work/repo",
					reviewArgs: ["diff", "--watch", "--agent-host", "seance", "--agent-target", "7"],
					tempDir,
					errorsPath: join(tempDir, "errors.txt"),
				};
				assert.deepEqual(await mux.runSplit(ctx), { status: 0 });
				assert.ok(newPanePolls >= 2);
				assert.deepEqual(focused, [7, 9]);
				const sendArgs = calls.find((c) => c[0] === "seance" && c.includes("send"));
				assert.equal(flagValue(sendArgs ?? [], "--socket"), socketPath);
				assert.equal(flagValue(sendArgs ?? [], "--surface"), "9");

				rmSync(statusPath, { force: true });
				failSend = true;
				assert.deepEqual(await mux.runSplit(ctx), { status: 1, error: "send failed" });
				assert.ok(calls.some((c) => c[0] === "seance" && c.includes("close-surface") && c.includes("9")));
			},
		);
	} finally {
		await new Promise<void>((resolve) => server.close(() => resolve()));
		rmSync(tempDir, { recursive: true, force: true });
	}
});

test("script-based splits redirect only stderr and keep stdout attached to the TTY", async () => {
	const tempDir = mkdtempSync(join(tmpdir(), "lumiere-mux-test-"));
	try {
		const errorsPath = join(tempDir, "errors.txt");
		const statusPath = join(tempDir, "status");
		let capturedScript = "";
		const pi = {
			async exec(command: string, args: string[]) {
				if (command === "tmux" && args[0] === "split-window") {
					const scriptPath = args[args.length - 1]!;
					capturedScript = readFileSync(scriptPath, "utf8");
					writeFileSync(statusPath, "0");
					return { code: 0, stdout: "%42\n", stderr: "", killed: false };
				}
				return { code: 0, stdout: "", stderr: "", killed: false };
			},
		} as unknown as ExtensionAPI;

		await withEnv({ TMUX: "/tmp/tmux-1000/default,1,0", TMUX_PANE: "%1" }, async () => {
			const mux = await detectMux(pi);
			assert.ok(mux);
			assert.equal(mux.name, "tmux");

			const run = await mux.runSplit({
				pi,
				lumiereBin: "lumiere",
				cwd: "/work/repo",
				reviewArgs: ["diff", "--watch", "--agent-host", "tmux", "--agent-target", "%1"],
				tempDir,
				errorsPath,
			});
			assert.deepEqual(run, { status: 0 });
			assert.match(capturedScript, /'lumiere' 'diff' '--watch'.*2> '.*errors\.txt'/);
			assert.doesNotMatch(capturedScript, /'lumiere' .* > /);
		});
	} finally {
		rmSync(tempDir, { recursive: true, force: true });
	}
});
