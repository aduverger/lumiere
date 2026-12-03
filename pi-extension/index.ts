/**
 * `/lumiere [args]` opens a Lumiere review.
 *
 * Inside a supported multiplexer or terminal (Rex, Herdr, Herdr Core + herdr-app, tmux,
 * Zellij, cmux, Kitty, iTerm2) the review opens in a split pane beside pi (zoomed where supported)
 * and is told which pane or terminal pi runs in.
 * Comments then reach the agent while the review stays open, and the agent answers in
 * the review with `lumiere thread`.
 *
 * Elsewhere pi's UI is suspended while Lumiere owns the terminal, and the comments
 * written to stdout when the review is sent with `s` are handed to the agent as a
 * user message.
 */

import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";

const LUMIERE_BIN = process.env.LUMIERE_BIN ?? "lumiere";
const DEFAULT_REVIEW_ARGS = ["diff", "origin/main...-", "--watch"];
const REX_SPLIT_DIRECTION = "right";
const REX_SPLIT_RATIO = "70";
// Herdr's --ratio sizes the original (left) pane, so 0.3 gives the new right pane 70%.
const HERDR_SPLIT_RATIO = "0.3";
const POLL_INTERVAL_MS = 150;
const LIVENESS_CHECK_EVERY_POLLS = 7;

/**
 * Zooms the pane this runs in to fill its window, then runs the command given as
 * arguments with stdout redirected to the file named by `$0` and stderr to `$1`.
 * Rex drops the zoom when the pane closes. A failed zoom leaves the split as it is.
 */
const ZOOM_THEN_REDIRECT_OUTPUT_TO_FIRST_ARGS =
	'rex zoom --on > /dev/null 2>&1; out="$0"; err="$1"; shift; "$@" > "$out" 2> "$err"';

const ANSI_STYLE = /\x1b\[[0-9;]*m/g;

const REVIEW_PROMPT = `I reviewed the changes in Lumiere and left the comments below.

Each comment names its file, its line or line range, and the side it is on: LEFT is the old version, RIGHT is the new one. When several repositories were reviewed, comments are grouped under a "# Repository: name (path)" heading.

Read the comments and inspect the relevant code. Respond here to each comment, grouped by repository and file, explaining whether you agree and what changes would address it.

Discuss the comments before implementing. Only make changes after explicit user approval.`;

type ReviewRun = { status: number | null; error?: string };

type SplitContext = {
	pi: ExtensionAPI;
	cwd: string;
	reviewArgs: string[];
	tempDir: string;
	annotationsPath: string;
	errorsPath: string;
};

type DetectedMux = {
	name: string;
	target: string;
	runSplit: (ctx: SplitContext) => Promise<ReviewRun>;
};

async function isOnPath(pi: ExtensionAPI, command: string): Promise<boolean> {
	const result = await pi.exec("sh", ["-c", 'command -v "$0"', command]);
	return result.code === 0;
}

function shQuote(value: string): string {
	return `'${value.replace(/'/g, "'\\''")}'`;
}

function writeRunScript(
	tempDir: string,
	annotationsPath: string,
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
		`${command} > ${shQuote(annotationsPath)} 2> ${shQuote(errorsPath)}`,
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
	if (!session || !block || !(await isOnPath(pi, "rex"))) return undefined;
	return {
		name: "rex",
		target: block,
		runSplit: async ({ pi: execPi, cwd, reviewArgs, annotationsPath, errorsPath }) => {
			// A Rex pane starts from Rex's environment, not pi's, so the editor that `e`
			// opens is passed on the command line.
			const editor = process.env.EDITOR;
			const result = await execPi.exec("rex", [
				"split",
				"-s",
				session,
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
				ZOOM_THEN_REDIRECT_OUTPUT_TO_FIRST_ARGS,
				annotationsPath,
				errorsPath,
				LUMIERE_BIN,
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
		runSplit: async ({ pi: execPi, cwd, reviewArgs, tempDir, annotationsPath, errorsPath }) => {
			const editor = process.env.EDITOR;
			const split = await execPi.exec(herdrBin, [
				"pane",
				"split",
				"--pane",
				paneId,
				"--direction",
				"right",
				"--ratio",
				HERDR_SPLIT_RATIO,
				"--cwd",
				cwd,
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

			await execPi.exec(herdrBin, ["pane", "zoom", "--pane", newPaneId, "--on"]);

			const statusPath = join(tempDir, "status");
			const scriptPath = writeRunScript(tempDir, annotationsPath, errorsPath, statusPath, [
				LUMIERE_BIN,
				...reviewArgs,
			]);
			const launch = await execPi.exec(herdrBin, [
				"pane",
				"run",
				newPaneId,
				`exec /bin/sh ${shQuote(scriptPath)}`,
			]);
			if (launch.code !== 0) {
				await execPi.exec(herdrBin, ["pane", "close", newPaneId]);
				return { status: launch.code, error: parseJsonError(launch.stdout, launch.stderr) };
			}

			return waitForExitStatus(statusPath, async () => {
				const check = await execPi.exec(herdrBin, ["pane", "get", newPaneId]);
				return check.code === 0;
			});
		},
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
		runSplit: async ({ pi: execPi, cwd, reviewArgs, tempDir, annotationsPath, errorsPath }) => {
			const statusPath = join(tempDir, "status");
			const scriptPath = writeRunScript(
				tempDir,
				annotationsPath,
				errorsPath,
				statusPath,
				[LUMIERE_BIN, ...reviewArgs],
				process.env.EDITOR,
			);
			const reviewName = `lumiere-${process.pid}-${Date.now().toString(36)}`;
			const payload = JSON.stringify({
				place: "right",
				folder: cwd,
				name: reviewName,
				argv: ["/bin/sh", scriptPath],
			});
			const open = await execPi.exec("herdr-app", ["do", "terminal.open", payload]);
			if (open.code !== 0) {
				return { status: open.code, error: parseJsonError(open.stdout, open.stderr) };
			}

			const currentStatus = await execPi.exec("herdr-app", ["status"]);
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
				await execPi.exec("herdr-app", ["do", "pane.zoom"]);
			}

			return waitForExitStatus(statusPath, async () => {
				const check = await execPi.exec("hc", ["get", "--json", "--", reviewName]);
				if (check.code !== 0) return false;
				try {
					const parsed = JSON.parse(check.stdout) as { state?: string };
					return parsed?.state === "live";
				} catch {
					return false;
				}
			});
		},
	};
}

async function detectTmux(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const { TMUX: tmuxEnv, TMUX_PANE: paneId } = process.env;
	if (!tmuxEnv || !paneId || !(await isOnPath(pi, "tmux"))) return undefined;
	return {
		name: "tmux",
		target: paneId,
		runSplit: async ({ pi: execPi, cwd, reviewArgs, tempDir, annotationsPath, errorsPath }) => {
			const statusPath = join(tempDir, "status");
			const scriptPath = writeRunScript(
				tempDir,
				annotationsPath,
				errorsPath,
				statusPath,
				[LUMIERE_BIN, ...reviewArgs],
				process.env.EDITOR,
			);
			const split = await execPi.exec("tmux", [
				"split-window",
				"-h",
				"-l",
				"70%",
				"-t",
				paneId,
				"-c",
				cwd,
				"-P",
				"-F",
				"#{pane_id}",
				"--",
				"/bin/sh",
				scriptPath,
			]);
			if (split.code !== 0) {
				return { status: split.code, error: split.stderr.trim() || split.stdout.trim() };
			}
			const newPaneId = split.stdout.trim();
			if (!newPaneId.startsWith("%")) {
				return { status: null, error: "tmux split-window did not return a pane ID" };
			}

			await execPi.exec("tmux", ["resize-pane", "-Z", "-t", newPaneId]);

			return waitForExitStatus(statusPath, async () => {
				const check = await execPi.exec("tmux", [
					"display-message",
					"-p",
					"-t",
					newPaneId,
					"#{pane_id}",
				]);
				return check.code === 0 && check.stdout.trim() === newPaneId;
			});
		},
	};
}

async function detectZellij(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const { ZELLIJ: zellijEnv, ZELLIJ_SESSION_NAME: sessionName, ZELLIJ_PANE_ID: rawPaneId } = process.env;
	if ((!zellijEnv && !sessionName) || !rawPaneId || !(await isOnPath(pi, "zellij"))) return undefined;
	const target = rawPaneId.startsWith("terminal_") ? rawPaneId : `terminal_${rawPaneId}`;
	return {
		name: "zellij",
		target,
		runSplit: async ({ pi: execPi, cwd, reviewArgs, tempDir, annotationsPath, errorsPath }) => {
			const statusPath = join(tempDir, "status");
			const scriptPath = writeRunScript(
				tempDir,
				annotationsPath,
				errorsPath,
				statusPath,
				[LUMIERE_BIN, ...reviewArgs],
				process.env.EDITOR,
			);
			let split = await execPi.exec("zellij", [
				"action",
				"new-pane",
				"-d",
				"right",
				"-c",
				"--near-current-pane",
				"--cwd",
				cwd,
				"--",
				"/bin/sh",
				scriptPath,
			]);
			if (split.code !== 0) {
				// Directional splits fail when floating panes are visible; fall back to an auto-placed pane.
				split = await execPi.exec("zellij", [
					"action",
					"new-pane",
					"-c",
					"--cwd",
					cwd,
					"--",
					"/bin/sh",
					scriptPath,
				]);
			}
			if (split.code !== 0) {
				return { status: split.code, error: split.stderr.trim() || split.stdout.trim() };
			}

			const newPaneId = split.stdout.trim();
			const match = /^terminal_(\d+)$/.exec(newPaneId);
			if (!match) {
				return { status: null, error: "zellij action new-pane did not return a pane ID" };
			}
			const newPaneNum = Number.parseInt(match[1], 10);

			await execPi.exec("zellij", ["action", "toggle-fullscreen", "-p", newPaneId]);

			return waitForExitStatus(statusPath, async () => {
				const check = await execPi.exec("zellij", ["action", "list-panes", "--all", "--json"]);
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
			});
		},
	};
}

async function detectCmux(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const surfaceId = process.env.CMUX_SURFACE_ID;
	if (!surfaceId || !(await isOnPath(pi, "cmux"))) return undefined;
	return {
		name: "cmux",
		target: surfaceId,
		runSplit: async ({ pi: execPi, cwd, reviewArgs, tempDir, annotationsPath, errorsPath }) => {
			const statusPath = join(tempDir, "status");
			const scriptPath = writeRunScript(
				tempDir,
				annotationsPath,
				errorsPath,
				statusPath,
				[LUMIERE_BIN, ...reviewArgs],
				process.env.EDITOR,
			);
			const split = await execPi.exec("cmux", [
				"--id-format",
				"both",
				"new-split",
				"right",
				"--surface",
				surfaceId,
				"--command",
				`cd ${shQuote(cwd)} && exec /bin/sh ${shQuote(scriptPath)}`,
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

			return waitForExitStatus(statusPath, async () => {
				const check = await execPi.exec("cmux", ["--id-format", "both", "tree", "--all", "--json"]);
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
			});
		},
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
		runSplit: async ({ pi: execPi, cwd, reviewArgs, tempDir, annotationsPath, errorsPath }) => {
			const statusPath = join(tempDir, "status");
			const scriptPath = writeRunScript(
				tempDir,
				annotationsPath,
				errorsPath,
				statusPath,
				[LUMIERE_BIN, ...reviewArgs],
				process.env.EDITOR,
			);
			const split = await execPi.exec("kitty", [
				"@",
				"--to",
				listenOn,
				"launch",
				"--type=window",
				"--location=vsplit",
				`--cwd=${cwd}`,
				`--match=window_id:${windowId}`,
				...(process.env.PATH ? ["--env", `PATH=${process.env.PATH}`] : []),
				"--",
				"/bin/sh",
				scriptPath,
			]);
			if (split.code !== 0) {
				return { status: split.code, error: split.stderr.trim() || split.stdout.trim() };
			}

			const newWindowId = split.stdout.trim();
			if (!/^[1-9]\d*$/.test(newWindowId)) {
				return { status: null, error: "kitty @ launch did not return a window ID" };
			}
			const newWindowNum = Number.parseInt(newWindowId, 10);

			return waitForExitStatus(statusPath, async () => {
				const check = await execPi.exec("kitty", [
					"@",
					"--to",
					listenOn,
					"ls",
					"--match",
					`id:${newWindowId}`,
				]);
				return check.code === 0 && kittyWindowExists(check.stdout, newWindowNum);
			});
		},
	};
}

const ITERM2_SESSION_EXISTS_JXA = `
function run(argv) {
  var targetId = argv.length > 0 ? String(argv[0] || "") : "";
  if (!targetId) return "false";
  var app;
  try {
    app = Application("iTerm2");
  } catch (e) {
    try {
      app = Application("com.googlecode.iterm2");
    } catch (_) {
      return "false";
    }
  }
  if (!app.running()) return "false";
  var windows = [];
  try { windows = app.windows(); } catch (_) {}
  for (var wi = 0; wi < windows.length; wi++) {
    var tabs = [];
    try { tabs = windows[wi].tabs(); } catch (_) {}
    for (var ti = 0; ti < tabs.length; ti++) {
      var sessions = [];
      try { sessions = tabs[ti].sessions(); } catch (_) {}
      for (var si = 0; si < sessions.length; si++) {
        var sid = "";
        try { sid = String(sessions[si].id() || ""); } catch (_) {}
        if (sid === targetId) return "true";
      }
    }
  }
  return "false";
}
`;

const ITERM2_SPLIT_JXA = `
function run(argv) {
  var targetId = argv.length > 0 ? String(argv[0] || "") : "";
  var cmd = argv.length > 1 ? String(argv[1] || "") : "";
  if (!targetId || !cmd) throw new Error("missing iTerm2 split arguments");
  var app;
  try {
    app = Application("iTerm2");
  } catch (e) {
    app = Application("com.googlecode.iterm2");
  }
  if (!app.running()) throw new Error("iTerm2 is not running");
  var windows = app.windows();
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
        if (sid === targetId) {
          var created = s.splitVerticallyWithSameProfile({ command: cmd });
          if (!created) throw new Error("iTerm2 split did not return a session");
          try { created.select(); } catch (_) {}
          return String(created.id() || "");
        }
      }
    }
  }
  throw new Error("iTerm2 session not found: " + targetId);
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

async function detectIterm2(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	const sessionId = normalizeIterm2SessionId(process.env.ITERM_SESSION_ID);
	if (!sessionId || !(await isOnPath(pi, "osascript"))) return undefined;
	if (!(await iterm2SessionExists(pi, sessionId))) return undefined;
	return {
		name: "iterm2",
		target: sessionId,
		runSplit: async ({ pi: execPi, cwd, reviewArgs, tempDir, annotationsPath, errorsPath }) => {
			const statusPath = join(tempDir, "status");
			const scriptPath = writeRunScript(
				tempDir,
				annotationsPath,
				errorsPath,
				statusPath,
				[LUMIERE_BIN, ...reviewArgs],
				process.env.EDITOR,
				{ cwd, path: process.env.PATH },
			);
			const splitCommand = `/bin/sh ${iterm2QuoteCommandArg(scriptPath)}`;
			const split = await execPi.exec("osascript", [
				"-l",
				"JavaScript",
				"-e",
				ITERM2_SPLIT_JXA,
				"--",
				sessionId,
				splitCommand,
			]);
			if (split.code !== 0) {
				return { status: split.code, error: split.stderr.trim() || split.stdout.trim() };
			}
			const newSessionId = normalizeIterm2SessionId(split.stdout);
			if (!newSessionId) {
				return { status: null, error: "iTerm2 split did not return a session ID" };
			}
			return waitForExitStatus(statusPath, () => iterm2SessionExists(execPi, newSessionId));
		},
	};
}

function muxDetectors(
	termProgram: string | undefined,
): Array<(pi: ExtensionAPI) => Promise<DetectedMux | undefined>> {
	switch (termProgram) {
		case "herdr":
			return [detectHerdr, detectZellij, detectTmux, detectCmux, detectRex, detectKitty, detectIterm2];
		case "tmux":
			return [detectTmux, detectZellij, detectHerdr, detectCmux, detectRex, detectKitty, detectIterm2];
		case "rex":
			return [detectZellij, detectRex, detectHerdr, detectTmux, detectCmux, detectKitty, detectIterm2];
		default:
			return [detectZellij, detectHerdr, detectTmux, detectCmux, detectRex, detectKitty, detectIterm2];
	}
}

async function detectMux(pi: ExtensionAPI): Promise<DetectedMux | undefined> {
	if (process.env.HC_TERMINAL_ID && process.env.HERDR_ENV !== "1") {
		return detectHerdrCore(pi);
	}
	for (const detect of muxDetectors(process.env.TERM_PROGRAM)) {
		const mux = await detect(pi);
		if (mux) return mux;
	}
	return undefined;
}

function hasFlag(args: string[], flag: string): boolean {
	return args.some((arg) => arg === flag || arg.startsWith(`${flag}=`));
}

function withAgentArgs(mux: DetectedMux | undefined, reviewArgs: string[]): string[] {
	if (reviewArgs[0] !== "diff") return reviewArgs;
	if (
		hasFlag(reviewArgs, "--agent-host") ||
		hasFlag(reviewArgs, "--agent-target") ||
		hasFlag(reviewArgs, "--agent-block")
	) {
		return reviewArgs;
	}
	if (!mux) {
		return [...reviewArgs, "--agent-host", "none"];
	}
	return [...reviewArgs, "--agent-host", mux.name, "--agent-target", mux.target];
}

async function runInPlace(
	ctx: ExtensionCommandContext,
	reviewArgs: string[],
	annotationsPath: string,
	errorsPath: string,
): Promise<ReviewRun> {
	const run = await ctx.ui.custom<ReviewRun>((tui, _theme, _keybindings, done) => {
		tui.stop();
		process.stdout.write("\x1b[2J\x1b[H");

		// Lumiere draws on /dev/tty when its stdout is not a terminal.
		const annotationsFile = openSync(annotationsPath, "w");
		const errorsFile = openSync(errorsPath, "w");
		const result = spawnSync(LUMIERE_BIN, reviewArgs, {
			cwd: ctx.cwd,
			stdio: ["inherit", annotationsFile, errorsFile],
		});
		closeSync(annotationsFile);
		closeSync(errorsFile);

		tui.start();
		tui.requestRender(true);
		done(result.error ? { status: null, error: result.error.message } : { status: result.status });

		return { render: () => [], invalidate: () => {} };
	});
	return run ?? { status: null, error: "pi could not hand over the terminal" };
}

/** Runs one review to its end and hands over what it wrote to stdout, if anything. */
async function runReview(
	pi: ExtensionAPI,
	ctx: ExtensionCommandContext,
	mux: DetectedMux | undefined,
	reviewArgs: string[],
): Promise<void> {
	const tempDir = mkdtempSync(join(tmpdir(), "lumiere-"));
	const annotationsPath = join(tempDir, "annotations.md");
	const errorsPath = join(tempDir, "errors.txt");
	try {
		const args = withAgentArgs(mux, reviewArgs);
		const run = mux
			? await mux.runSplit({
					pi,
					cwd: ctx.cwd,
					reviewArgs: args,
					tempDir,
					annotationsPath,
					errorsPath,
				})
			: await runInPlace(ctx, args, annotationsPath, errorsPath);

		if (run.status !== 0) {
			const lumiereErrors = existsSync(errorsPath)
				? readFileSync(errorsPath, "utf8").replace(ANSI_STYLE, "").trim()
				: "";
			const reason = lumiereErrors || run.error;
			const detail = reason ? `: ${reason}` : "";
			ctx.ui.notify(`lumiere did not finish (status ${run.status})${detail}`, "error");
			return;
		}

		const annotations = existsSync(annotationsPath)
			? readFileSync(annotationsPath, "utf8").trim()
			: "";
		if (!annotations) {
			ctx.ui.notify("lumiere: review closed, nothing left to send", "info");
			return;
		}

		const message = `${REVIEW_PROMPT}\n\n${annotations}`;
		if (ctx.isIdle()) {
			pi.sendUserMessage(message);
		} else {
			pi.sendUserMessage(message, { deliverAs: "followUp" });
		}
	} finally {
		rmSync(tempDir, { recursive: true, force: true });
	}
}

async function review(pi: ExtensionAPI, ctx: ExtensionCommandContext, args: string): Promise<void> {
	if (ctx.mode !== "tui") {
		ctx.ui.notify("/lumiere needs pi's interactive terminal UI", "warning");
		return;
	}
	if (!(await isOnPath(pi, LUMIERE_BIN))) {
		ctx.ui.notify(`${LUMIERE_BIN} was not found. Install it or set LUMIERE_BIN.`, "error");
		return;
	}

	const reviewArgs = args.trim() ? args.trim().split(/\s+/) : DEFAULT_REVIEW_ARGS;
	const mux = await detectMux(pi);
	if (!mux) {
		await runReview(pi, ctx, undefined, reviewArgs);
		return;
	}
	// Not awaited: pi delivers nothing to the agent while a command handler runs, and
	// the agent has to receive comments and answer them while the review is open.
	runReview(pi, ctx, mux, reviewArgs).catch((error: unknown) => {
		try {
			ctx.ui.notify(`lumiere: ${error instanceof Error ? error.message : String(error)}`, "error");
		} catch {
			// The session this review was started from is gone; there is nowhere to report to.
		}
	});
}

export default function (pi: ExtensionAPI) {
	pi.registerCommand("lumiere", {
		description: "Review changes in Lumiere and discuss the comments with the agent",
		handler: (args, ctx) => review(pi, ctx, args),
	});
}
