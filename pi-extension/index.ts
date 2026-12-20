/**
 * `/lumiere [args]` opens a Lumiere review.
 *
 * Inside a supported multiplexer or terminal (Rex, Herdr, Herdr Core + herdr-app, tmux,
 * Zellij, cmux, Kitty, iTerm2) the review opens in a split pane beside pi (zoomed where supported)
 * and is told which pane or terminal pi runs in.
 * Comments then reach the agent while the review stays open, and the agent answers in
 * the review with `lumiere_reply`.
 *
 * Elsewhere pi's UI is suspended while Lumiere owns the terminal and attaches directly
 * to the current persisted pi session via headless Pi RPC (or `pi:new` if the session is
 * not persisted yet). When Lumiere exits, pi reloads the session file if new review turns
 * were written to it.
 */

import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdtempSync, openSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionCommandContext, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { type DetectedMux, detectMux, isOnPath, type ReviewRun } from "./mux.ts";
import {
	isLumiereDisplayMode,
	LUMIERE_DISPLAY_MODES,
	registerLumiereReviewDisplay,
	type ReviewDisplayController,
} from "./review-display.ts";

const DEFAULT_REVIEW_ARGS: readonly string[] = ["diff", "--watch"];
const DIRECT_BRANCH_ENTRY_TYPE = "lumiere-direct-branch";
const TOOL_RESTORE_ENTRY_TYPE = "lumiere-tool-restore";
const DIRECT_TOOL_FLAGS_ENV = "LUMIERE_PI_DIRECT_TOOL_FLAGS";
const PENDING_TOOL_RESTORE_KEY = Symbol.for("@aduverger/pi-lumiere/pending-tool-restore");

const ANSI_STYLE = /\x1b\[[0-9;]*m/g;

const GLOBAL_VALUE_FLAGS = new Set(["--config", "--vcs"]);

type PendingToolRestore = {
	sessionFile: string;
	tools: string[];
};

function getLumiereBin(): string {
	return process.env.LUMIERE_BIN ?? "lumiere";
}

function getPendingToolRestore(): PendingToolRestore | undefined {
	return (globalThis as Record<symbol, PendingToolRestore | undefined>)[PENDING_TOOL_RESTORE_KEY];
}

function setPendingToolRestore(value: PendingToolRestore | undefined): void {
	const store = globalThis as Record<symbol, PendingToolRestore | undefined>;
	if (value === undefined) {
		delete store[PENDING_TOOL_RESTORE_KEY];
	} else {
		store[PENDING_TOOL_RESTORE_KEY] = value;
	}
}

function sameToolSet(left: readonly string[], right: readonly string[]): boolean {
	if (left.length !== right.length) return false;
	const rightSet = new Set(right);
	return left.every((tool) => rightSet.has(tool));
}

type CliToolPolicy = { mode: "explicit" } | { mode: "default"; modifiers: string[] };

function splitToolList(raw: string): string[] {
	return raw
		.split(",")
		.map((entry) => entry.trim())
		.filter((entry) => entry.length > 0);
}

function parseCliToolPolicy(argv: readonly string[]): CliToolPolicy {
	let noTools = false;
	let noBuiltinTools = false;
	let toolsArg: string[] | undefined;

	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i]!;
		if (arg === "--") break;
		if (arg === "--no-tools" || arg === "-nt") {
			noTools = true;
		} else if (arg === "--no-builtin-tools" || arg === "-nbt") {
			noBuiltinTools = true;
		} else if ((arg === "--tools" || arg === "-t") && i + 1 < argv.length) {
			toolsArg = splitToolList(argv[++i]!);
		} else if (arg.startsWith("--tools=")) {
			toolsArg = splitToolList(arg.slice("--tools=".length));
		} else if (arg.startsWith("-t=")) {
			toolsArg = splitToolList(arg.slice("-t=".length));
		}
	}

	if (noTools || noBuiltinTools) {
		return { mode: "explicit" };
	}
	if (toolsArg !== undefined) {
		const isModifier = (entry: string) => entry.startsWith("+") || entry.startsWith("-");
		if (toolsArg.length > 0 && toolsArg.every(isModifier)) {
			return { mode: "default", modifiers: toolsArg };
		}
		return { mode: "explicit" };
	}
	return { mode: "default", modifiers: [] };
}

function applyToolModifiers(tools: readonly string[], modifiers: readonly string[]): string[] {
	const result = [...tools];
	for (const modifier of modifiers) {
		const name = modifier.slice(1).trim();
		if (!name) continue;
		if (modifier.startsWith("-")) {
			const idx = result.indexOf(name);
			if (idx !== -1) result.splice(idx, 1);
		} else if (modifier.startsWith("+") && !result.includes(name)) {
			result.push(name);
		}
	}
	return result;
}

function extractCliToolFlags(argv: readonly string[]): string[] {
	const flags: string[] = [];
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i]!;
		if (arg === "--") break;
		if (arg === "--no-tools" || arg === "-nt") {
			flags.push("--no-tools");
		} else if (arg === "--no-builtin-tools" || arg === "-nbt") {
			flags.push("--no-builtin-tools");
		} else if ((arg === "--tools" || arg === "-t") && i + 1 < argv.length) {
			const val = argv[++i]!.trim();
			if (val) flags.push("--tools", val);
		} else if (arg.startsWith("--tools=")) {
			const val = arg.slice("--tools=".length).trim();
			if (val) flags.push("--tools", val);
		} else if (arg.startsWith("-t=")) {
			const val = arg.slice("-t=".length).trim();
			if (val) flags.push("--tools", val);
		} else if ((arg === "--exclude-tools" || arg === "-xt") && i + 1 < argv.length) {
			const val = argv[++i]!.trim();
			if (val) flags.push("--exclude-tools", val);
		} else if (arg.startsWith("--exclude-tools=")) {
			const val = arg.slice("--exclude-tools=".length).trim();
			if (val) flags.push("--exclude-tools", val);
		} else if (arg.startsWith("-xt=")) {
			const val = arg.slice("-xt=".length).trim();
			if (val) flags.push("--exclude-tools", val);
		}
	}
	return flags;
}

function branchRemovedAnyTool(ctx: ExtensionContext, expectedTools: readonly string[]): boolean {
	const expected = new Set(expectedTools);
	const branch = ctx.sessionManager.getBranch();
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i];
		if (!entry) continue;
		if (entry.type === "message" && entry.message.role === "system") {
			const removed = (entry.message as { toolsRemoved?: Array<{ name?: string }> }).toolsRemoved;
			return Array.isArray(removed) && removed.some((tool) => typeof tool?.name === "string" && expected.has(tool.name));
		}
	}
	return false;
}

function findBranchToolRestore(ctx: ExtensionContext): string[] | undefined {
	const branch = ctx.sessionManager.getBranch();
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i];
		if (!entry) continue;
		if (entry.type === "message" && entry.message.role === "system") {
			// A subsequent turn persisted the branch's canonical tool declarations.
			return undefined;
		}
		if (entry.type === "custom" && entry.customType === TOOL_RESTORE_ENTRY_TYPE) {
			const tools = (entry.data as { tools?: unknown } | undefined)?.tools;
			if (Array.isArray(tools) && tools.every((tool): tool is string => typeof tool === "string")) {
				return tools;
			}
			return undefined;
		}
	}
	return undefined;
}

function restoreToolsFromBranchIfNeeded(
	pi: ExtensionAPI,
	ctx: ExtensionContext,
	argv: readonly string[] = process.argv.slice(2),
): void {
	const policy = parseCliToolPolicy(argv);
	if (policy.mode === "explicit") return;

	const savedTools = findBranchToolRestore(ctx);
	if (!savedTools) return;

	const availableTools = new Set(pi.getAllTools().map((tool) => tool.name));
	const desiredTools = applyToolModifiers(savedTools, policy.modifiers).filter((tool) =>
		availableTools.has(tool),
	);
	if (!sameToolSet(pi.getActiveTools(), desiredTools)) {
		pi.setActiveTools(desiredTools);
	}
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
	directToolFlags: readonly string[],
): Promise<ReviewRun> {
	const run = await ctx.ui.custom<ReviewRun>((tui, _theme, _keybindings, done) => {
		tui.stop();
		process.stdout.write("\x1b[2J\x1b[H");

		// Keep stdout on the real TTY; only redirect stderr so crashes surface in pi.
		const errorsFile = openSync(errorsPath, "w");
		const env: NodeJS.ProcessEnv = { ...process.env };
		delete env[DIRECT_TOOL_FLAGS_ENV];
		if (directToolFlags.length > 0) {
			env[DIRECT_TOOL_FLAGS_ENV] = JSON.stringify(directToolFlags);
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

		const sessionFile = ctx.sessionManager.getSessionFile();
		const inPlace = resolveInPlaceTarget(sessionFile);
		const args = withAgentArgs(undefined, reviewArgs, inPlace.target);
		const isDirectLaunch = Boolean(inPlace.snapshot && sessionFile) && args.includes(inPlace.target);

		let baselineSnapshot = inPlace.snapshot;
		let previousTools: string[] | undefined;
		if (isDirectLaunch && sessionFile) {
			previousTools = pi.getActiveTools();
			if (persistActiveTreeLeafIfNeeded(pi, ctx)) {
				baselineSnapshot = snapshotFile(sessionFile);
			}
		}

		const directToolFlags = isDirectLaunch ? extractCliToolFlags(process.argv.slice(2)) : [];
		const run = await runInPlace(ctx, lumiereBin, args, errorsPath, directToolFlags);
		const failureMessage = formatRunFailure(run, errorsPath);
		let switched = false;

		if (isDirectLaunch && baselineSnapshot && sessionFile) {
			const after = snapshotFile(sessionFile);
			if (after && (after.size !== baselineSnapshot.size || after.mtimeMs !== baselineSnapshot.mtimeMs)) {
				if (previousTools) {
					setPendingToolRestore({ sessionFile, tools: previousTools });
				}
				try {
					const switchResult = await ctx.switchSession(sessionFile, {
						withSession: async (freshCtx) => {
							if (failureMessage) {
								freshCtx.ui.notify(failureMessage, "error");
							}
						},
					});
					switched = !switchResult.cancelled;
				} finally {
					setPendingToolRestore(undefined);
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
	pi.on("session_start", (_event, ctx) => {
		const pending = getPendingToolRestore();
		if (pending && ctx.sessionManager.getSessionFile() === pending.sessionFile) {
			setPendingToolRestore(undefined);
			const activeChanged = !sameToolSet(pi.getActiveTools(), pending.tools);
			if (activeChanged) {
				pi.setActiveTools(pending.tools);
			}
			if (activeChanged || branchRemovedAnyTool(ctx, pending.tools)) {
				pi.appendEntry(TOOL_RESTORE_ENTRY_TYPE, { tools: pending.tools });
			}
			return;
		}
		restoreToolsFromBranchIfNeeded(pi, ctx);
	});
	pi.on("session_tree", (_event, ctx) => {
		restoreToolsFromBranchIfNeeded(pi, ctx);
	});
	pi.registerCommand("lumiere", {
		description: "Review changes in Lumiere or switch transcript display (`/lumiere display [natural|raw|off]`)",
		getArgumentCompletions: getLumiereArgumentCompletions,
		handler: (args, ctx) => review(pi, ctx, display, args),
	});
}
