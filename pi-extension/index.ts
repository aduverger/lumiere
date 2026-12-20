/**
 * `/lumiere [args]` opens a Lumiere review.
 *
 * Inside a supported multiplexer or terminal (Rex, Herdr, Herdr Core + herdr-app, tmux,
 * Zellij, cmux, Kitty, iTerm2) the review opens in a split pane beside pi (zoomed where supported)
 * and is told which pane or terminal pi runs in.
 * Comments then reach the agent while the review stays open, and the agent answers in
 * the review with `lumiere_reply`.
 *
 * Elsewhere pi's UI is suspended while Lumiere owns the terminal and attaches to the
 * current persisted pi session via headless Pi RPC (directly in auto mode, forked in
 * read-only mode, or `pi:new` if the session is not persisted yet). When Lumiere exits,
 * pi reloads the session file if new review turns were written to it.
 */

import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdtempSync, openSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join, resolve } from "node:path";
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { type DetectedMux, detectMux, isOnPath, type ReviewRun } from "./mux.ts";
import {
	isLumiereDisplayMode,
	LUMIERE_DISPLAY_MODES,
	registerLumiereReviewDisplay,
	type ReviewDisplayController,
} from "./review-display.ts";

const DEFAULT_REVIEW_ARGS: readonly string[] = ["diff", "--watch"];
const DIRECT_BRANCH_ENTRY_TYPE = "lumiere-direct-branch";
const CALLER_PI_FLAGS_ENV = "LUMIERE_PI_CALLER_FLAGS";
const SESSION_DIR_ENV = "PI_CODING_AGENT_SESSION_DIR";
const AGENT_DIR_ENV = "PI_CODING_AGENT_DIR";
const READ_ONLY_FILE_TOOLS = ["read", "grep", "find", "ls"] as const;

const ANSI_STYLE = /\x1b\[[0-9;]*m/g;

const GLOBAL_VALUE_FLAGS = new Set(["--config", "--vcs"]);

function getLumiereBin(): string {
	return process.env.LUMIERE_BIN ?? "lumiere";
}

function readOptionValue(
	argv: readonly string[],
	index: number,
	longFlag: string,
	shortFlag: string,
): { value: string; nextIndex: number } | undefined {
	const arg = argv[index]!;
	if ((arg === longFlag || arg === shortFlag) && index + 1 < argv.length) {
		return { value: argv[index + 1]!.trim(), nextIndex: index + 1 };
	}
	if (arg.startsWith(`${longFlag}=`)) {
		return { value: arg.slice(longFlag.length + 1).trim(), nextIndex: index };
	}
	if (arg.startsWith(`${shortFlag}=`)) {
		return { value: arg.slice(shortFlag.length + 1).trim(), nextIndex: index };
	}
	return undefined;
}

function hasFlag(argv: readonly string[], longFlag: string): boolean {
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i]!;
		if (arg === "--") break;
		if ((arg === longFlag && i + 1 < argv.length) || arg.startsWith(`${longFlag}=`)) {
			return true;
		}
	}
	return false;
}

function extractCallerPiFlags(
	argv: readonly string[],
	isProjectTrusted: boolean,
	activeTools: readonly string[],
	model?: { provider?: string; id?: string },
): string[] {
	const flags: string[] = [];
	const excludedTools = new Set<string>();
	let hasExplicitToolRestriction = false;
	if (!isProjectTrusted) {
		flags.push("--no-approve");
	}
	if (model?.provider && model?.id) {
		flags.push("--provider", model.provider, "--model", model.id);
	}
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i]!;
		if (arg === "--") break;
		if (arg === "--no-tools" || arg === "-nt") {
			flags.push("--no-tools");
			hasExplicitToolRestriction = true;
		} else if (arg === "--no-builtin-tools" || arg === "-nbt") {
			flags.push("--no-builtin-tools");
			hasExplicitToolRestriction = true;
		} else if (arg === "--no-mcp") {
			flags.push("--no-mcp");
		} else if (arg === "--no-extensions" || arg === "-ne") {
			flags.push("--no-extensions");
		} else if (arg === "--no-context-files" || arg === "-nc") {
			flags.push("--no-context-files");
		} else if (arg === "--no-skills" || arg === "-ns") {
			flags.push("--no-skills");
		} else if (arg === "--no-session") {
			flags.push("--no-session");
		} else {
			const tools = readOptionValue(argv, i, "--tools", "-t");
			if (tools) {
				flags.push("--tools", tools.value);
				hasExplicitToolRestriction = true;
				i = tools.nextIndex;
				continue;
			}
			const excluded = readOptionValue(argv, i, "--exclude-tools", "-xt");
			if (excluded) {
				for (const name of excluded.value.split(",").map((s) => s.trim()).filter(Boolean)) {
					excludedTools.add(name);
				}
				i = excluded.nextIndex;
			}
		}
	}
	if (hasExplicitToolRestriction) {
		const active = new Set(activeTools);
		for (const tool of READ_ONLY_FILE_TOOLS) {
			if (!active.has(tool)) {
				excludedTools.add(tool);
			}
		}
	}
	if (excludedTools.size > 0) {
		flags.push("--exclude-tools", [...excludedTools].join(","));
	}
	return flags;
}

/**
 * Splits a shell-style argument string supporting single quotes, double quotes,
 * and backslash escapes.
 */
export function splitShellArgs(input: string): { args: string[] } | { error: string } {
	const args: string[] = [];
	let current = "";
	let hasToken = false;
	let quote: "'" | '"' | null = null;

	for (let i = 0; i < input.length; i++) {
		const ch = input[i]!;

		if (quote === "'") {
			if (ch === "'") {
				quote = null;
			} else {
				current += ch;
			}
			continue;
		}

		if (quote === '"') {
			if (ch === '"') {
				quote = null;
			} else if (ch === "\\") {
				const next = input[i + 1];
				if (next === undefined) {
					return { error: 'Unterminated double quote in /lumiere arguments' };
				}
				if (next === "\n") {
					i += 1;
				} else if (next === "\r" && input[i + 2] === "\n") {
					i += 2;
				} else if (next === '"' || next === "\\" || next === "$" || next === "`") {
					current += next;
					i += 1;
				} else {
					current += ch;
				}
			} else {
				current += ch;
			}
			continue;
		}

		if (/\s/.test(ch)) {
			if (hasToken) {
				args.push(current);
				current = "";
				hasToken = false;
			}
			continue;
		}

		if (ch === "'" || ch === '"') {
			quote = ch;
			hasToken = true;
			continue;
		}

		if (ch === "\\") {
			const next = input[i + 1];
			if (next === undefined) {
				return { error: "Trailing backslash in /lumiere arguments" };
			}
			if (next === "\n") {
				i += 1;
				continue;
			}
			if (next === "\r" && input[i + 2] === "\n") {
				i += 2;
				continue;
			}
			current += next;
			hasToken = true;
			i += 1;
			continue;
		}

		current += ch;
		hasToken = true;
	}

	if (quote === "'") {
		return { error: "Unterminated single quote in /lumiere arguments" };
	}
	if (quote === '"') {
		return { error: "Unterminated double quote in /lumiere arguments" };
	}
	if (hasToken) {
		args.push(current);
	}
	return { args };
}

function findSubcommandIndex(args: readonly string[]): number {
	for (let i = 0; i < args.length; i++) {
		const arg = args[i]!;
		if (arg === "--") {
			return -1;
		}
		if (GLOBAL_VALUE_FLAGS.has(arg)) {
			i += 1;
			continue;
		}
		if (arg.startsWith("-")) {
			continue;
		}
		return i;
	}
	return -1;
}

function hasFlagBeforeDoubleDash(args: readonly string[], startIndex: number, flag: string): boolean {
	for (let i = startIndex; i < args.length; i++) {
		const arg = args[i]!;
		if (arg === "--") return false;
		if (arg === flag || arg.startsWith(`${flag}=`)) return true;
	}
	return false;
}

type FileSnapshot = { size: number; mtimeMs: number };

function snapshotFile(path: string | undefined): FileSnapshot | undefined {
	if (!path) return undefined;
	try {
		const stats = statSync(path);
		return { size: stats.size, mtimeMs: stats.mtimeMs };
	} catch {
		return undefined;
	}
}

export function resolveInPlaceTarget(sessionFile: string | undefined): {
	target: string;
	snapshot?: FileSnapshot;
} {
	const snapshot = snapshotFile(sessionFile);
	if (snapshot && sessionFile) {
		return { target: `pi:direct:${sessionFile}`, snapshot };
	}
	return { target: "pi:new" };
}

export function withAgentArgs(
	mux: Pick<DetectedMux, "name" | "target"> | undefined,
	reviewArgs: readonly string[],
	inPlaceTarget = "pi:new",
): string[] {
	const subcommandIndex = findSubcommandIndex(reviewArgs);
	if (subcommandIndex === -1 || reviewArgs[subcommandIndex] !== "diff") {
		return [...reviewArgs];
	}
	const diffFlagStart = subcommandIndex + 1;
	if (
		hasFlagBeforeDoubleDash(reviewArgs, diffFlagStart, "--agent-host") ||
		hasFlagBeforeDoubleDash(reviewArgs, diffFlagStart, "--agent-target")
	) {
		return [...reviewArgs];
	}
	const extra = mux
		? ["--agent-host", mux.name, "--agent-target", mux.target]
		: ["--agent-host", "headless", "--agent-target", inPlaceTarget];
	const doubleDashIndex = reviewArgs.indexOf("--", diffFlagStart);
	if (doubleDashIndex === -1) {
		return [...reviewArgs, ...extra];
	}
	return [
		...reviewArgs.slice(0, doubleDashIndex),
		...extra,
		...reviewArgs.slice(doubleDashIndex),
	];
}

async function runInPlace(
	ctx: ExtensionCommandContext,
	lumiereBin: string,
	reviewArgs: string[],
	errorsPath: string,
	callerFlags: readonly string[],
	customSessionDir: string | undefined,
): Promise<ReviewRun> {
	const run = await ctx.ui.custom<ReviewRun>((tui, _theme, _keybindings, done) => {
		tui.stop();
		process.stdout.write("\x1b[2J\x1b[H");

		// Keep stdout on the real TTY; only redirect stderr so crashes surface in pi.
		const errorsFile = openSync(errorsPath, "w");
		const env: NodeJS.ProcessEnv = { ...process.env };
		delete env[CALLER_PI_FLAGS_ENV];
		if (callerFlags.length > 0) {
			env[CALLER_PI_FLAGS_ENV] = JSON.stringify(callerFlags);
		}
		if (customSessionDir) {
			env[SESSION_DIR_ENV] = customSessionDir;
		}
		const rawAgentDir = process.env[AGENT_DIR_ENV]?.trim();
		if (rawAgentDir && !rawAgentDir.startsWith("~") && !isAbsolute(rawAgentDir)) {
			env[AGENT_DIR_ENV] = resolve(process.cwd(), rawAgentDir);
		}
		const result = spawnSync(lumiereBin, reviewArgs, {
			cwd: ctx.cwd,
			env,
			stdio: ["inherit", "inherit", errorsFile],
		});
		closeSync(errorsFile);

		tui.start();
		tui.requestRender(true);
		done(result.error ? { status: null, error: result.error.message } : { status: result.status });

		return { render: () => [], invalidate: () => {} };
	});
	return run ?? { status: null, error: "pi could not hand over the terminal" };
}

function formatRunFailure(run: ReviewRun, errorsPath: string): string | undefined {
	if (run.status === 0) return undefined;
	const lumiereErrors = existsSync(errorsPath)
		? readFileSync(errorsPath, "utf8").replace(ANSI_STYLE, "").trim()
		: "";
	const reason = lumiereErrors || run.error;
	const detail = reason ? `: ${reason}` : "";
	return `lumiere did not finish (status ${run.status})${detail}`;
}

function persistActiveTreeLeafIfNeeded(pi: ExtensionAPI, ctx: ExtensionCommandContext): boolean {
	const entries = ctx.sessionManager.getEntries();
	const lastEntryId = entries.length > 0 ? entries[entries.length - 1]!.id : null;
	if (ctx.sessionManager.getLeafId() === lastEntryId) {
		return false;
	}
	pi.appendEntry(DIRECT_BRANCH_ENTRY_TYPE, {});
	return true;
}

/** Runs one review to its end, surfacing any startup/crash errors in pi. */
async function runReview(
	pi: ExtensionAPI,
	ctx: ExtensionCommandContext,
	mux: DetectedMux | undefined,
	reviewArgs: readonly string[],
): Promise<void> {
	const lumiereBin = getLumiereBin();
	const tempDir = mkdtempSync(join(tmpdir(), "lumiere-"));
	const errorsPath = join(tempDir, "errors.txt");
	try {
		if (mux) {
			const run = await mux.runSplit({
				pi,
				lumiereBin,
				cwd: ctx.cwd,
				reviewArgs: withAgentArgs(mux, reviewArgs),
				tempDir,
				errorsPath,
			});
			const failureMessage = formatRunFailure(run, errorsPath);
			if (failureMessage) {
				ctx.ui.notify(failureMessage, "error");
			}
			return;
		}

		const rawSessionFile = ctx.sessionManager.getSessionFile();
		const sessionFile = rawSessionFile ? resolve(ctx.cwd, rawSessionFile) : undefined;
		const inPlace = resolveInPlaceTarget(sessionFile);
		const args = withAgentArgs(undefined, reviewArgs, inPlace.target);
		const isDirectLaunch = Boolean(inPlace.snapshot && sessionFile) && args.includes(inPlace.target);

		let baselineSnapshot = inPlace.snapshot;
		if (isDirectLaunch && sessionFile && persistActiveTreeLeafIfNeeded(pi, ctx)) {
			baselineSnapshot = snapshotFile(sessionFile);
		}

		const outerArgv = process.argv.slice(2);
		const callerFlags = extractCallerPiFlags(
			outerArgv,
			ctx.isProjectTrusted(),
			pi.getActiveTools(),
			ctx.model,
		);
		const rawSessionDir = ctx.sessionManager.getSessionDir();
		const customSessionDir =
			rawSessionDir && (!isAbsolute(rawSessionDir) || hasFlag(outerArgv, "--session-dir"))
				? resolve(ctx.cwd, rawSessionDir)
				: undefined;
		const run = await runInPlace(ctx, lumiereBin, args, errorsPath, callerFlags, customSessionDir);
		const failureMessage = formatRunFailure(run, errorsPath);
		let switched = false;

		if (isDirectLaunch && baselineSnapshot && sessionFile) {
			const after = snapshotFile(sessionFile);
			if (after && (after.size !== baselineSnapshot.size || after.mtimeMs !== baselineSnapshot.mtimeMs)) {
				const switchResult = await ctx.switchSession(sessionFile, {
					withSession: async (freshCtx) => {
						if (failureMessage) {
							freshCtx.ui.notify(failureMessage, "error");
						}
					},
				});
				switched = !switchResult.cancelled;
				if (switchResult.cancelled) {
					ctx.ui.notify(
						"lumiere updated the session file, but Pi did not reload it; run /resume before continuing",
						"warning",
					);
				}
			}
		}

		if (failureMessage && !switched) {
			ctx.ui.notify(failureMessage, "error");
		}
	} finally {
		rmSync(tempDir, { recursive: true, force: true });
	}
}

const DISPLAY_MODE_DESCRIPTIONS: Record<(typeof LUMIERE_DISPLAY_MODES)[number], string> = {
	natural: "Show review comments and replies as a normal conversation",
	raw: "Show raw Lumiere prompts and tool call details",
	off: "Hide Lumiere review comments and replies from the transcript",
};

function getLumiereArgumentCompletions(argumentPrefix: string) {
	const trimmed = argumentPrefix.trimStart();
	if (trimmed === "" || "display".startsWith(trimmed)) {
		return [
			{
				value: "display ",
				label: "display",
				description: "Set or cycle Lumiere transcript display mode (natural | raw | off)",
			},
		];
	}
	if (trimmed.startsWith("display ")) {
		const modePrefix = trimmed.slice("display".length).trimStart();
		const matches = LUMIERE_DISPLAY_MODES.filter((mode) => mode.startsWith(modePrefix));
		if (matches.length === 0) return null;
		return matches.map((mode) => ({
			value: `display ${mode}`,
			label: `display ${mode}`,
			description: DISPLAY_MODE_DESCRIPTIONS[mode],
		}));
	}
	return null;
}

function handleDisplaySubcommand(
	display: ReviewDisplayController,
	ctx: ExtensionCommandContext,
	args: string,
): boolean {
	const trimmed = args.trim();
	if (trimmed !== "display" && !trimmed.startsWith("display ")) {
		return false;
	}
	const modeArg = trimmed.slice("display".length).trim();
	if (!modeArg) {
		display.cycleMode(ctx);
		return true;
	}
	if (!isLumiereDisplayMode(modeArg)) {
		ctx.ui.notify(
			`Unknown Lumiere display mode "${modeArg}". Use: /lumiere display [${LUMIERE_DISPLAY_MODES.join("|")}]`,
			"warning",
		);
		return true;
	}
	display.setMode(modeArg, ctx);
	return true;
}

async function review(
	pi: ExtensionAPI,
	ctx: ExtensionCommandContext,
	display: ReviewDisplayController,
	args: string,
): Promise<void> {
	if (handleDisplaySubcommand(display, ctx, args)) {
		return;
	}
	if (ctx.mode !== "tui") {
		ctx.ui.notify("/lumiere needs pi's interactive terminal UI", "warning");
		return;
	}
	const lumiereBin = getLumiereBin();
	if (!(await isOnPath(pi, lumiereBin))) {
		ctx.ui.notify(`${lumiereBin} was not found. Install it or set LUMIERE_BIN.`, "error");
		return;
	}

	const parsedArgs = splitShellArgs(args);
	if ("error" in parsedArgs) {
		ctx.ui.notify(parsedArgs.error, "warning");
		return;
	}
	const reviewArgs = parsedArgs.args.length > 0 ? parsedArgs.args : DEFAULT_REVIEW_ARGS;
	const mux = await detectMux(pi);
	if (!mux) {
		if (!ctx.isIdle()) {
			ctx.ui.notify("Wait for the current turn to finish before running /lumiere", "warning");
			return;
		}
		if (hasFlag(process.argv.slice(2), "--api-key")) {
			ctx.ui.notify(
				"/lumiere cannot forward an inline --api-key in headless mode; configure the API key via environment/auth settings or run inside a supported multiplexer",
				"warning",
			);
			return;
		}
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
	const display = registerLumiereReviewDisplay(pi, getLumiereBin());
	pi.registerCommand("lumiere", {
		description: "Review changes in Lumiere or switch transcript display (`/lumiere display [natural|raw|off]`)",
		getArgumentCompletions: getLumiereArgumentCompletions,
		handler: (args, ctx) => review(pi, ctx, display, args),
	});
}
