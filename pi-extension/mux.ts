/**
 * Multiplexer and terminal detection plus split-pane launching for `/lumiere`.
 *
 * Supports Rex, Herdr, Herdr Core + herdr-app, tmux, Zellij, cmux, Kitty, iTerm2,
 * and Seance.
 */

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const REX_SPLIT_DIRECTION = "right";
const REX_SPLIT_RATIO = "70";
// Herdr's --ratio sizes the original (left) pane, so 0.3 gives the new right pane 70%.
const HERDR_SPLIT_RATIO = "0.3";
const POLL_INTERVAL_MS = 150;
const LIVENESS_CHECK_EVERY_POLLS = 7;

/**
 * Zooms the pane this runs in to fill its window, then runs the command given as
 * arguments with stderr redirected to the file named by `$0` while keeping stdout on the TTY.
 * Rex drops the zoom when the pane closes. A failed zoom leaves the split as it is.
 */
const ZOOM_THEN_REDIRECT_STDERR_TO_FIRST_ARG =
	'rex zoom --on > /dev/null 2>&1; exec "$@" 2> "$0"';

export type ReviewRun = { status: number | null; error?: string };

export type SplitContext = {
	pi: ExtensionAPI;
	lumiereBin: string;
	cwd: string;
	reviewArgs: string[];
	tempDir: string;
	errorsPath: string;
};

export type DetectedMux = {
	name: string;
	target: string;
	runSplit: (ctx: SplitContext) => Promise<ReviewRun>;
};

type ScriptSplitSpec = {
	scriptOptions?: { cwd?: string; path?: string };
	exportEditor?: boolean;
	open: (scriptPath: string) => Promise<{ id: string } | ReviewRun>;
	isAlive: (id: string) => Promise<boolean>;
};

export async function isOnPath(pi: ExtensionAPI, command: string): Promise<boolean> {
	const result = await pi.exec("sh", ["-c", 'command -v "$0"', command]);
	return result.code === 0;
}

function shQuote(value: string): string {
	return `'${value.replace(/'/g, "'\\''")}'`;
}

function writeRunScript(
	tempDir: string,
	errorsPath: string,
	statusPath: string,
	commandArgs: string[],
	editor?: string,
	options?: { cwd?: string; path?: string },
): string {
	const scriptPath = join(tempDir, "run.sh");
	const statusTmpPath = `${statusPath}.tmp`;
	const command = commandArgs.map(shQuote).join(" ");
	const writeStatus = `printf '%s' "$rc" > ${shQuote(statusTmpPath)} && mv ${shQuote(statusTmpPath)} ${shQuote(statusPath)}`;
	const lines = ["#!/bin/sh"];
	if (options?.cwd) {
		lines.push(
			`cd ${shQuote(options.cwd)} 2> ${shQuote(errorsPath)} || { rc=$?; ${writeStatus}; exit "$rc"; }`,
		);
	}
	if (options?.path) {
		lines.push(`export PATH=${shQuote(options.path)}`);
	}
	if (editor) {
		lines.push(`export EDITOR=${shQuote(editor)}`);
	}
	lines.push(
		`${command} 2> ${shQuote(errorsPath)}`,
		"rc=$?",
		writeStatus,
		'exit "$rc"',
		"",
	);
	writeFileSync(scriptPath, lines.join("\n"), { mode: 0o700 });
	return scriptPath;
}

function sleep(ms: number): Promise<void> {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

function readExitStatus(statusPath: string): ReviewRun | undefined {
	if (!existsSync(statusPath)) return undefined;
	const parsed = Number.parseInt(readFileSync(statusPath, "utf8").trim(), 10);
	return { status: Number.isNaN(parsed) ? null : parsed };
}

async function waitForExitStatus(
	statusPath: string,
	isPaneAlive: () => Promise<boolean>,
): Promise<ReviewRun> {
	let polls = 0;
	while (true) {
		const recorded = readExitStatus(statusPath);
		if (recorded) return recorded;
		polls += 1;
		if (polls % LIVENESS_CHECK_EVERY_POLLS === 0 && !(await isPaneAlive())) {
			return readExitStatus(statusPath) ?? { status: 0 };
		}
		await sleep(POLL_INTERVAL_MS);
	}
}

async function runScriptSplit(ctx: SplitContext, spec: ScriptSplitSpec): Promise<ReviewRun> {
	const statusPath = join(ctx.tempDir, "status");
	const scriptPath = writeRunScript(
		ctx.tempDir,
		ctx.errorsPath,
		statusPath,
		[ctx.lumiereBin, ...ctx.reviewArgs],
		spec.exportEditor === false ? undefined : process.env.EDITOR,
		spec.scriptOptions,
	);
	const opened = await spec.open(scriptPath);
	if ("status" in opened) return opened;
	return waitForExitStatus(statusPath, () => spec.isAlive(opened.id));
}

function parseJsonError(stdout: string, stderr: string): string {
	for (const candidate of [stderr.trim(), stdout.trim()]) {
		if (!candidate) continue;
		try {
			const parsed = JSON.parse(candidate) as { error?: string | { message?: string } };
			if (typeof parsed?.error === "string" && parsed.error) return parsed.error;
			if (typeof parsed?.error === "object" && parsed.error?.message) return parsed.error.message;
		} catch {
			// Not JSON; fall through.
		}
		return candidate;
	}
	return "";
}

async function detectRex(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const { REX_SESSION: session, REX_BLOCK: block } = process.env;
	if (!block || !(await isOnPath(pi, "rex"))) return undefined;
	return {
		name: "rex",
		target: block,
		runSplit: async ({ pi: execPi, lumiereBin, cwd, reviewArgs, errorsPath }) => {
			// A Rex pane starts from Rex's environment, not pi's, so the editor that `e`
			// opens is passed on the command line.
			const editor = process.env.EDITOR;
			const result = await execPi.exec("rex", [
				"split",
				...(session ? ["-s", session] : []),
				"-b",
				block,
				`--split=${REX_SPLIT_DIRECTION}`,
				"--ratio",
				REX_SPLIT_RATIO,
				"--wait",
				"-c",
				cwd,
				"--",
				...(editor ? ["env", `EDITOR=${editor}`] : []),
				"sh",
				"-c",
				ZOOM_THEN_REDIRECT_STDERR_TO_FIRST_ARG,
				errorsPath,
				lumiereBin,
				...reviewArgs,
			]);
			return { status: result.code, error: result.stderr.trim() };
		},
	};
}

async function detectHerdr(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const paneId = process.env.HERDR_PANE_ID;
	if (process.env.HERDR_ENV !== "1" || !paneId) return undefined;
	const herdrBin = process.env.HERDR_BIN_PATH || "herdr";
	if (!(await isOnPath(pi, herdrBin))) return undefined;
	return {
		name: "herdr",
		target: paneId,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				exportEditor: false,
				open: async (scriptPath) => {
					const editor = process.env.EDITOR;
					const split = await ctx.pi.exec(herdrBin, [
						"pane",
						"split",
						"--pane",
						paneId,
						"--direction",
						"right",
						"--ratio",
						HERDR_SPLIT_RATIO,
						"--cwd",
						ctx.cwd,
						"--focus",
						...(editor ? ["--env", `EDITOR=${editor}`] : []),
					]);
					if (split.code !== 0) {
						return { status: split.code, error: parseJsonError(split.stdout, split.stderr) };
					}

					let newPaneId: string | undefined;
					try {
						const parsed = JSON.parse(split.stdout) as { result?: { pane?: { pane_id?: string } } };
						newPaneId = parsed?.result?.pane?.pane_id;
					} catch {
						// Handled below.
					}
					if (!newPaneId) {
						return { status: null, error: "herdr pane split did not return a pane ID" };
					}

					await ctx.pi.exec(herdrBin, ["pane", "zoom", "--pane", newPaneId, "--on"]);

					const launch = await ctx.pi.exec(herdrBin, [
						"pane",
						"run",
						newPaneId,
						`exec /bin/sh ${shQuote(scriptPath)}`,
					]);
					if (launch.code !== 0) {
						await ctx.pi.exec(herdrBin, ["pane", "close", newPaneId]);
						return { status: launch.code, error: parseJsonError(launch.stdout, launch.stderr) };
					}
					return { id: newPaneId };
				},
				isAlive: async (newPaneId) => {
					const check = await ctx.pi.exec(herdrBin, ["pane", "get", newPaneId]);
					return check.code === 0;
				},
			}),
	};
}

async function detectHerdrCore(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const terminalId = process.env.HC_TERMINAL_ID;
	if (!terminalId || process.env.HERDR_ENV === "1") return undefined;
	if (!(await isOnPath(pi, "hc")) || !(await isOnPath(pi, "herdr-app"))) return undefined;
	const appStatus = await pi.exec("herdr-app", ["status"]);
	if (appStatus.code !== 0) return undefined;
	return {
		name: "herdr-core",
		target: terminalId,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				open: async (scriptPath) => {
					const reviewName = `lumiere-${process.pid}-${Date.now().toString(36)}`;
					const payload = JSON.stringify({
						place: "right",
						folder: ctx.cwd,
						name: reviewName,
						argv: ["/bin/sh", scriptPath],
					});
					const open = await ctx.pi.exec("herdr-app", ["do", "terminal.open", payload]);
					if (open.code !== 0) {
						return { status: open.code, error: parseJsonError(open.stdout, open.stderr) };
					}

					const currentStatus = await ctx.pi.exec("herdr-app", ["status"]);
					let alreadyZoomed = false;
					if (currentStatus.code === 0) {
						try {
							const parsed = JSON.parse(currentStatus.stdout) as { zoom?: boolean; zoomed?: boolean };
							alreadyZoomed = Boolean(parsed?.zoom || parsed?.zoomed);
						} catch {
							// Ignore parse failures and attempt zoom.
						}
					}
					if (!alreadyZoomed) {
						await ctx.pi.exec("herdr-app", ["do", "pane.zoom"]);
					}
					return { id: reviewName };
				},
				isAlive: async (reviewName) => {
					const check = await ctx.pi.exec("hc", ["get", "--json", "--", reviewName]);
					if (check.code !== 0) return false;
					try {
						const parsed = JSON.parse(check.stdout) as { state?: string };
						return parsed?.state === "live";
					} catch {
						return false;
					}
				},
			}),
	};
}

async function detectTmux(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const { TMUX: tmuxEnv, TMUX_PANE: paneId } = process.env;
	if (!tmuxEnv || !paneId || !(await isOnPath(pi, "tmux"))) return undefined;
	return {
		name: "tmux",
		target: paneId,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				open: async (scriptPath) => {
					const split = await ctx.pi.exec("tmux", [
						"split-window",
						"-h",
						"-l",
						"70%",
						"-t",
						paneId,
						"-c",
						ctx.cwd,
						"-P",
						"-F",
						"#{pane_id}",
						"--",
						"/bin/sh",
						scriptPath,
					]);
					if (split.code !== 0) {
						return { status: split.code, error: parseJsonError(split.stdout, split.stderr) };
					}
					const newPaneId = split.stdout.trim();
					if (!newPaneId.startsWith("%")) {
						return { status: null, error: "tmux split-window did not return a pane ID" };
					}
					await ctx.pi.exec("tmux", ["resize-pane", "-Z", "-t", newPaneId]);
					return { id: newPaneId };
				},
				isAlive: async (newPaneId) => {
					const check = await ctx.pi.exec("tmux", [
						"display-message",
						"-p",
						"-t",
						newPaneId,
						"#{pane_id}",
					]);
					return check.code === 0 && check.stdout.trim() === newPaneId;
				},
			}),
	};
}

async function detectZellij(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const { ZELLIJ: zellijEnv, ZELLIJ_SESSION_NAME: sessionName, ZELLIJ_PANE_ID: rawPaneId } = process.env;
	if ((!zellijEnv && !sessionName) || !rawPaneId || !(await isOnPath(pi, "zellij"))) return undefined;
	const target = rawPaneId.startsWith("terminal_") ? rawPaneId : `terminal_${rawPaneId}`;
	return {
		name: "zellij",
		target,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				open: async (scriptPath) => {
					let split = await ctx.pi.exec("zellij", [
						"action",
						"new-pane",
						"-d",
						"right",
						"-c",
						"--near-current-pane",
						"--cwd",
						ctx.cwd,
						"--",
						"/bin/sh",
						scriptPath,
					]);
					if (split.code !== 0) {
						// Directional splits fail when floating panes are visible; fall back to an auto-placed pane.
						split = await ctx.pi.exec("zellij", [
							"action",
							"new-pane",
							"-c",
							"--cwd",
							ctx.cwd,
							"--",
							"/bin/sh",
							scriptPath,
						]);
					}
					if (split.code !== 0) {
						return { status: split.code, error: parseJsonError(split.stdout, split.stderr) };
					}

					const newPaneId = split.stdout.trim();
					const match = /^terminal_(\d+)$/.exec(newPaneId);
					const paneNum = match?.[1];
					if (!paneNum) {
						return { status: null, error: "zellij action new-pane did not return a pane ID" };
					}
					await ctx.pi.exec("zellij", ["action", "toggle-fullscreen", "-p", newPaneId]);
					return { id: paneNum };
				},
				isAlive: async (paneNumStr) => {
					const newPaneNum = Number.parseInt(paneNumStr, 10);
					const check = await ctx.pi.exec("zellij", ["action", "list-panes", "--all", "--json"]);
					if (check.code !== 0) return false;
					try {
						const panes = JSON.parse(check.stdout) as Array<{
							id?: number;
							is_plugin?: boolean;
							exited?: boolean;
						}>;
						return panes.some((pane) => !pane.is_plugin && pane.id === newPaneNum && !pane.exited);
					} catch {
						return false;
					}
				},
			}),
	};
}

async function detectCmux(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const surfaceId = process.env.CMUX_SURFACE_ID;
	if (!surfaceId || !(await isOnPath(pi, "cmux"))) return undefined;
	return {
		name: "cmux",
		target: surfaceId,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				open: async (scriptPath) => {
					const split = await ctx.pi.exec("cmux", [
						"--id-format",
						"both",
						"new-split",
						"right",
						"--surface",
						surfaceId,
						"--command",
						`cd ${shQuote(ctx.cwd)} && exec /bin/sh ${shQuote(scriptPath)}`,
						"--json",
					]);
					if (split.code !== 0) {
						return { status: split.code, error: parseJsonError(split.stdout, split.stderr) };
					}

					let newSurfaceId: string | undefined;
					try {
						const parsed = JSON.parse(split.stdout) as {
							surface_id?: string;
							surface_ref?: string;
						};
						newSurfaceId = parsed?.surface_id || parsed?.surface_ref;
					} catch {
						// Handled below.
					}
					if (!newSurfaceId) {
						return { status: null, error: "cmux new-split did not return a surface ID" };
					}
					return { id: newSurfaceId };
				},
				isAlive: async (newSurfaceId) => {
					const check = await ctx.pi.exec("cmux", ["--id-format", "both", "tree", "--all", "--json"]);
					if (check.code !== 0) return false;
					try {
						const tree = JSON.parse(check.stdout) as {
							windows?: Array<{
								workspaces?: Array<{
									panes?: Array<{
										surfaces?: Array<{ id?: string; ref?: string }>;
									}>;
								}>;
							}>;
						};
						return (tree.windows ?? []).some((win) =>
							(win.workspaces ?? []).some((ws) =>
								(ws.panes ?? []).some((pane) =>
									(pane.surfaces ?? []).some(
										(surface) => surface.id === newSurfaceId || surface.ref === newSurfaceId,
									),
								),
							),
						);
					} catch {
						return false;
					}
				},
			}),
	};
}

function kittyWindowExists(stdout: string, windowNum: number): boolean {
	try {
		const osWindows = JSON.parse(stdout) as Array<{
			tabs?: Array<{
				windows?: Array<{ id?: number }>;
			}>;
		}>;
		return osWindows.some((osw) =>
			(osw.tabs ?? []).some((tab) =>
				(tab.windows ?? []).some((win) => win.id === windowNum),
			),
		);
	} catch {
		return false;
	}
}

async function detectKitty(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const { KITTY_LISTEN_ON: listenOn, KITTY_WINDOW_ID: windowId } = process.env;
	if (!listenOn || !windowId || !/^[1-9]\d*$/.test(windowId) || !(await isOnPath(pi, "kitty"))) {
		return undefined;
	}
	const windowNum = Number.parseInt(windowId, 10);
	const probe = await pi.exec("kitty", ["@", "--to", listenOn, "ls", "--match", `id:${windowId}`]);
	if (probe.code !== 0 || !kittyWindowExists(probe.stdout, windowNum)) return undefined;
	return {
		name: "kitty",
		target: windowId,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				open: async (scriptPath) => {
					const split = await ctx.pi.exec("kitty", [
						"@",
						"--to",
						listenOn,
						"launch",
						"--type=window",
						"--location=vsplit",
						`--cwd=${ctx.cwd}`,
						`--match=window_id:${windowId}`,
						...(process.env.PATH ? ["--env", `PATH=${process.env.PATH}`] : []),
						"--",
						"/bin/sh",
						scriptPath,
					]);
					if (split.code !== 0) {
						return { status: split.code, error: parseJsonError(split.stdout, split.stderr) };
					}

					const newWindowId = split.stdout.trim();
					if (!/^[1-9]\d*$/.test(newWindowId)) {
						return { status: null, error: "kitty @ launch did not return a window ID" };
					}
					return { id: newWindowId };
				},
				isAlive: async (newWindowId) => {
					const newWindowNum = Number.parseInt(newWindowId, 10);
					const check = await ctx.pi.exec("kitty", [
						"@",
						"--to",
						listenOn,
						"ls",
						"--match",
						`id:${newWindowId}`,
					]);
					return check.code === 0 && kittyWindowExists(check.stdout, newWindowNum);
				},
			}),
	};
}

const ITERM2_FIND_SESSION_JS = `
function findItermSession(targetId, strict) {
  var app;
  try {
    app = Application("iTerm2");
  } catch (e) {
    try {
      app = Application("com.googlecode.iterm2");
    } catch (e2) {
      if (strict) throw e2;
      return null;
    }
  }
  if (!app.running()) {
    if (strict) throw new Error("iTerm2 is not running");
    return null;
  }
  var windows = [];
  if (strict) {
    windows = app.windows();
  } else {
    try { windows = app.windows(); } catch (_) {}
  }
  for (var wi = 0; wi < windows.length; wi++) {
    var tabs = [];
    try { tabs = windows[wi].tabs(); } catch (_) {}
    for (var ti = 0; ti < tabs.length; ti++) {
      var sessions = [];
      try { sessions = tabs[ti].sessions(); } catch (_) {}
      for (var si = 0; si < sessions.length; si++) {
        var s = sessions[si];
        var sid = "";
        try { sid = String(s.id() || ""); } catch (_) {}
        if (sid === targetId) return s;
      }
    }
  }
  return null;
}
`;

const ITERM2_SESSION_EXISTS_JXA = `${ITERM2_FIND_SESSION_JS}
function run(argv) {
  var targetId = argv.length > 0 ? String(argv[0] || "") : "";
  return targetId && findItermSession(targetId, false) ? "true" : "false";
}
`;

const ITERM2_SPLIT_JXA = `${ITERM2_FIND_SESSION_JS}
function run(argv) {
  var targetId = argv.length > 0 ? String(argv[0] || "") : "";
  var cmd = argv.length > 1 ? String(argv[1] || "") : "";
  if (!targetId || !cmd) throw new Error("missing iTerm2 split arguments");
  var s = findItermSession(targetId, true);
  if (!s) throw new Error("iTerm2 session not found: " + targetId);
  var created = s.splitVerticallyWithSameProfile({ command: cmd });
  if (!created) throw new Error("iTerm2 split did not return a session");
  try { created.select(); } catch (_) {}
  return String(created.id() || "");
}
`;

function iterm2QuoteCommandArg(value: string): string {
	// Escape literal backslashes for iTerm2's strict interpolated-string evaluator before
	// single-quoting without backslashes (`'"'"'`), so paths with `'`, `\`, or `\(` survive intact.
	const escaped = value.replace(/\\/g, "\\\\").replace(/'/g, `'"'"'`);
	return `'${escaped}'`;
}

function normalizeIterm2SessionId(raw: string | undefined): string | undefined {
	if (!raw) return undefined;
	const trimmed = raw.trim();
	const colon = trimmed.lastIndexOf(":");
	const guid = (colon >= 0 ? trimmed.slice(colon + 1) : trimmed).trim();
	return guid || undefined;
}

async function iterm2SessionExists(pi: ExtensionAPI, sessionId: string): Promise<boolean> {
	const check = await pi.exec("osascript", [
		"-l",
		"JavaScript",
		"-e",
		ITERM2_SESSION_EXISTS_JXA,
		"--",
		sessionId,
	]);
	return check.code === 0 && check.stdout.trim() === "true";
}

type SeanceRpcResponse = {
	ok?: boolean;
	result?: unknown;
	error?: { message?: string };
};

function parsePositiveIntId(raw: string | undefined): { id: string; num: number } | undefined {
	const trimmed = raw?.trim();
	if (!trimmed || !/^[1-9]\d*$/.test(trimmed)) return undefined;
	const num = Number.parseInt(trimmed, 10);
	if (!Number.isSafeInteger(num)) return undefined;
	return { id: trimmed, num };
}

function seanceRequest(
	socketPath: string,
	method: string,
	params?: Record<string, unknown>,
): Promise<unknown> {
	return new Promise((resolve, reject) => {
		const socket = createConnection(socketPath);
		let data = "";
		let settled = false;
		const finish = (error?: Error, value?: unknown) => {
			if (settled) return;
			settled = true;
			socket.destroy();
			if (error) {
				reject(error);
			} else {
				resolve(value);
			}
		};

		socket.setTimeout(2000, () => finish(new Error("seance socket timed out")));
		socket.on("connect", () => {
			const request = params ? { id: "1", method, params } : { id: "1", method };
			socket.write(`${JSON.stringify(request)}\n`);
		});
		socket.on("data", (chunk: Buffer) => {
			data += chunk.toString("utf8");
			const newline = data.indexOf("\n");
			if (newline < 0) return;
			try {
				const response = JSON.parse(data.slice(0, newline)) as SeanceRpcResponse;
				if (response.ok) {
					finish(undefined, response.result);
				} else {
					finish(new Error(response.error?.message ?? "seance request failed"));
				}
			} catch (error) {
				finish(error instanceof Error ? error : new Error(String(error)));
			}
		});
		socket.on("close", () => finish(new Error("seance socket closed before responding")));
		socket.on("error", (error) => finish(error));
	});
}

async function seanceSurfaceAlive(socketPath: string, surfaceNum: number): Promise<boolean> {
	try {
		const result = (await seanceRequest(socketPath, "surface.health", {
			surface_id: surfaceNum,
		})) as { alive?: boolean } | undefined;
		return result?.alive === true;
	} catch {
		return false;
	}
}

async function focusSeanceSurface(socketPath: string, surfaceNum: number): Promise<boolean> {
	try {
		await seanceRequest(socketPath, "surface.focus", { surface_id: surfaceNum });
		return true;
	} catch {
		return false;
	}
}

async function waitForSeanceSurface(socketPath: string, surfaceNum: number): Promise<boolean> {
	// GTK4 realizes the new Ghostty GLArea asynchronously after `surface.split`;
	// `surface.health` flips to `alive: true` once `pane.surface` is ready for input.
	const deadline = Date.now() + 10_000;
	while (Date.now() < deadline) {
		if (await seanceSurfaceAlive(socketPath, surfaceNum)) return true;
		await sleep(100);
	}
	return false;
}

async function detectSeance(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const socketPath = process.env.SEANCE_SOCKET_PATH?.trim();
	const surface = parsePositiveIntId(process.env.SEANCE_SURFACE_ID || process.env.SEANCE_PANEL_ID);
	if (!socketPath || !surface || !(await isOnPath(pi, "seance"))) {
		return undefined;
	}
	if (!(await seanceSurfaceAlive(socketPath, surface.num))) {
		return undefined;
	}
	return {
		name: "seance",
		target: surface.id,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				scriptOptions: process.env.PATH ? { cwd: ctx.cwd, path: process.env.PATH } : { cwd: ctx.cwd },
				open: async (scriptPath) => {
					await focusSeanceSurface(socketPath, surface.num);
					const split = await ctx.pi.exec("seance", [
						"ctl",
						"--socket",
						socketPath,
						"--json",
						"split",
					]);
					if (split.code !== 0) {
						return { status: split.code, error: parseJsonError(split.stdout, split.stderr) };
					}

					let created: { id: string; num: number } | undefined;
					try {
						const parsed = JSON.parse(split.stdout) as { surface_id?: number | string };
						if (parsed.surface_id !== undefined) {
							created = parsePositiveIntId(String(parsed.surface_id));
						}
					} catch {
						// Handled below.
					}
					if (!created) {
						return { status: null, error: "seance split did not return a surface ID" };
					}

					const closeCreated = () =>
						ctx.pi.exec("seance", ["ctl", "--socket", socketPath, "close-surface", created.id]);

					if (!(await focusSeanceSurface(socketPath, created.num))) {
						await closeCreated();
						return { status: null, error: "seance could not focus the new pane" };
					}
					if (!(await waitForSeanceSurface(socketPath, created.num))) {
						await closeCreated();
						return { status: null, error: "seance pane did not start a shell" };
					}

					const command = `exec /bin/sh ${shQuote(scriptPath)}\n`;
					const sent = await ctx.pi.exec("seance", [
						"ctl",
						"--socket",
						socketPath,
						"--surface",
						created.id,
						"send",
						command,
					]);
					if (sent.code !== 0) {
						await closeCreated();
						return { status: sent.code, error: parseJsonError(sent.stdout, sent.stderr) };
					}
					return { id: created.id };
				},
				isAlive: async (createdId) => {
					const parsed = parsePositiveIntId(createdId);
					return parsed ? seanceSurfaceAlive(socketPath, parsed.num) : false;
				},
			}),
	};
}

async function detectIterm2(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const sessionId = normalizeIterm2SessionId(process.env.ITERM_SESSION_ID);
	if (!sessionId || !(await isOnPath(pi, "osascript"))) return undefined;
	if (!(await iterm2SessionExists(pi, sessionId))) return undefined;
	return {
		name: "iterm2",
		target: sessionId,
		runSplit: (ctx) =>
			runScriptSplit(ctx, {
				scriptOptions: process.env.PATH ? { cwd: ctx.cwd, path: process.env.PATH } : { cwd: ctx.cwd },
				open: async (scriptPath) => {
					const splitCommand = `/bin/sh ${iterm2QuoteCommandArg(scriptPath)}`;
					const split = await ctx.pi.exec("osascript", [
						"-l",
						"JavaScript",
						"-e",
						ITERM2_SPLIT_JXA,
						"--",
						sessionId,
						splitCommand,
					]);
					if (split.code !== 0) {
						return { status: split.code, error: parseJsonError(split.stdout, split.stderr) };
					}
					const newSessionId = normalizeIterm2SessionId(split.stdout);
					if (!newSessionId) {
						return { status: null, error: "iTerm2 split did not return a session ID" };
					}
					return { id: newSessionId };
				},
				isAlive: (newSessionId) => iterm2SessionExists(ctx.pi, newSessionId),
			}),
	};
}

type MuxDetector = (pi: ExtensionAPI) => Promise<DetectedMux | undefined>;

const BASE_MUX_DETECTORS: MuxDetector[] = [
	detectZellij,
	detectHerdr,
	detectTmux,
	detectCmux,
	detectRex,
	detectKitty,
	detectIterm2,
	detectSeance,
];

function muxDetectors(termProgram: string | undefined): MuxDetector[] {
	const prioritized: Partial<Record<string, { detector: MuxDetector; index: number }>> = {
		herdr: { detector: detectHerdr, index: 0 },
		tmux: { detector: detectTmux, index: 0 },
		// Zellij preserves outer TERM_PROGRAM=rex, so keep detectZellij ahead of detectRex.
		rex: { detector: detectRex, index: 1 },
	};
	const match = termProgram ? prioritized[termProgram] : undefined;
	if (!match) return BASE_MUX_DETECTORS;
	const ordered = BASE_MUX_DETECTORS.filter((detector) => detector !== match.detector);
	ordered.splice(match.index, 0, match.detector);
	return ordered;
}

export async function detectMux(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	if (process.env.HC_TERMINAL_ID && process.env.HERDR_ENV !== "1") {
		return detectHerdrCore(pi);
	}
	for (const detect of muxDetectors(process.env.TERM_PROGRAM)) {
		const mux = await detect(pi);
		if (mux) return mux;
	}
	return undefined;
}
