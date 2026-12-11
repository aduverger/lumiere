/**
 * Transcript display modes (`natural` | `raw` | `off`) and `lumiere_reply` tool for
 * the Lumiere Pi extension.
 *
 * - Incoming Lumiere review prompts are parsed once in the `input` hook and persisted as
 *   `lumiere-review` custom messages so the LLM still receives the full instructions while
 *   the TUI renders them according to the active display mode.
 * - When `lumiere_reply` is active, the instruction line sent to the LLM is rewritten to
 *   call `lumiere_reply` instead of shelling out through `bash`, giving structured arguments
 *   and full `renderShell: "self"` control.
 * - Every custom TUI component caches its rendered lines by `(width, mode, expanded, revision)`
 *   and returns the same array reference on cache hits so scrolling does zero re-parsing.
 */

import type {
	AgentToolResult,
	ExtensionAPI,
	ExtensionContext,
	Theme,
	ToolRenderResultOptions,
} from "@earendil-works/pi-coding-agent";
import { getLanguageFromPath, getMarkdownTheme } from "@earendil-works/pi-coding-agent";
import { Box, type Component, Container, Markdown, Spacer, Text } from "@earendil-works/pi-tui";
import { Type } from "typebox";

export type LumiereDisplayMode = "natural" | "raw" | "off";

export const LUMIERE_DISPLAY_MODES: readonly LumiereDisplayMode[] = ["natural", "raw", "off"];
const DEFAULT_DISPLAY_MODE: LumiereDisplayMode = "natural";
export const LUMIERE_REVIEW_MESSAGE_TYPE = "lumiere-review";
export const LUMIERE_DISPLAY_ENTRY_TYPE = "lumiere-display";
export const LUMIERE_REPLY_TOOL_NAME = "lumiere_reply";

const REVIEW_PROMPT_START = "Lumiere review comments. Answer each thread below with:\n";
const REVIEW_TRAILER_PREFIX = "<!-- lumiere:v1 ";
const REVIEW_TRAILER_SUFFIX = " -->";
/** After the trailer, only a host envelope closer such as `</hc>` may follow. */
const REVIEW_TRAILING_TEXT_PATTERN = /^(?:<\/[\w-]+>)?\s*$/;
const OPENING_FENCE_PATTERN = /^(`{3,})$/;
const THREAD_HEADER_PATTERN = /^## Thread ([a-zA-Z0-9_-]+) · (.+)$/;
const REPO_HEADER_PATTERN = /^# Repository: (.+?) \((.+)\)$/;
const LINE_REF_PATTERN = /^(.+?)\s+(lines?\s+\d+(?:-\d+)?)\s+\((LEFT|RIGHT)\)$/;
const ANSI_STYLE_PATTERN = /\x1b\[[0-9;]*m/g;
const ANSI_CSI_PATTERN = /\x1b\[[0-9;?]*[ -/]*[@-~]/g;
const CONTROL_CHAR_PATTERN = /[\x00-\x1f\x7f]/g;
const MAX_RAW_BODY_PREVIEW_LINES = 6;

interface ParsedThreadMeta {
	id: string;
	filename: string;
	location: string;
}

interface LumiereReviewDetails {
	rawContent: string;
	naturalMarkdown: string;
	/** Text the user typed ahead of the review; stays visible when reviews are hidden. */
	draft?: string;
	repoPath?: string;
	threads: ParsedThreadMeta[];
}

export interface ParsedLumierePrompt {
	repoPath: string;
	/** Text surrounding the prompt in the same message (a typed draft, a terminal-host envelope). */
	leadingText: string;
	trailingText: string;
	extraHeaderLines: string[];
	bodyWithoutTrailer: string;
	commentsMarkdown: string;
	naturalMarkdown: string;
	threads: ParsedThreadMeta[];
}

interface LumiereReplyDetails {
	threadId: string;
	repo: string;
	body: string;
	location: string;
}

interface ThreadReplyJson {
	id: string;
	file: string;
	side: "old" | "new" | null;
	start_line: number | null;
	end_line: number | null;
}

const LUMIERE_REPLY_PARAMETERS = Type.Object({
	thread_id: Type.String({ description: "Lumiere thread ID to reply to (for example `cd21bcf3`)." }),
	body: Type.String({ description: "Markdown reply text to post in the thread." }),
	repo: Type.Optional(
		Type.String({
			description: "Repository or workspace path for the review (defaults to the current working directory).",
		}),
	),
});

function parseThreadHeader(rawHeader: string): {
	id: string;
	filename: string;
	location: string;
	naturalHeading: string;
} | undefined {
	const match = THREAD_HEADER_PATTERN.exec(rawHeader);
	const id = match?.[1];
	const rest = match?.[2];
	if (!id || !rest) return undefined;
	const parts = rest.split(" · ");
	const targetPart = parts[0] ?? "";
	const flags = parts.slice(1);

	let filename = targetPart;
	let lineDisplay = "";
	let sideSuffix = "";

	const lineMatch = LINE_REF_PATTERN.exec(targetPart);
	if (lineMatch?.[1] && lineMatch[2] && lineMatch[3]) {
		filename = lineMatch[1];
		const rawLines = lineMatch[2];
		const side = lineMatch[3];
		lineDisplay = rawLines.replace(/^lines?\s+/, ":");
		if (side === "LEFT") {
			sideSuffix = " (old)";
		}
	}

	const isOutdated = flags.some((flag) => flag.startsWith("outdated"));
	const isResolved = flags.includes("resolved");
	const location = `${filename}${lineDisplay}${sideSuffix}`;

	let naturalHeading = `**${location}**`;
	if (isOutdated) naturalHeading += " *(outdated)*";
	if (isResolved) naturalHeading += " *(resolved)*";

	return { id, filename, location, naturalHeading };
}

function isClosingAnchorFence(lines: string[], index: number, fence: string): boolean {
	if (lines[index] !== fence) return false;
	const next = lines[index + 1];
	return (
		next === undefined ||
		next === "" ||
		/^\(\d+ more lines\)$/.test(next)
	);
}

/**
 * Converts Lumiere's `Thread::describe` markdown into a natural review message:
 * strips thread IDs / `awaiting your reply` metadata, adds language tags to anchored
 * code fences for syntax highlighting, and removes the leading `you: ` prefix.
 */
export function formatNaturalReviewMarkdown(
	commentsMarkdown: string,
	languageForPath: (filePath: string) => string | undefined = getLanguageFromPath,
): { naturalMarkdown: string; threads: ParsedThreadMeta[] } {
	const lines = commentsMarkdown.replace(/\r\n/g, "\n").split("\n");
	const out: string[] = [];
	const threads: ParsedThreadMeta[] = [];

	let currentFile: string | undefined;
	let awaitingAnchorFence = false;
	let anchorFence: string | undefined;
	let afterBlankOrHeader = true;
	let hasThreadInSection = false;

	for (let i = 0; i < lines.length; i++) {
		const line = lines[i] ?? "";

		if (anchorFence !== undefined) {
			out.push(line);
			if (isClosingAnchorFence(lines, i, anchorFence)) {
				anchorFence = undefined;
			}
			continue;
		}

		if (awaitingAnchorFence) {
			if (line === "") {
				out.push(line);
				continue;
			}
			awaitingAnchorFence = false;
			const fenceMatch = OPENING_FENCE_PATTERN.exec(line);
			if (fenceMatch?.[1]) {
				const lang = currentFile ? languageForPath(currentFile) ?? "" : "";
				anchorFence = fenceMatch[1];
				out.push(`${anchorFence}${lang}`);
				afterBlankOrHeader = false;
				continue;
			}
		}

		const repoMatch = REPO_HEADER_PATTERN.exec(line);
		if (repoMatch) {
			if (out.length > 0 && out[out.length - 1] !== "") {
				out.push("");
			}
			out.push(`### ${repoMatch[1]}`);
			afterBlankOrHeader = true;
			hasThreadInSection = false;
			continue;
		}

		const thread = parseThreadHeader(line);
		if (thread) {
			if (hasThreadInSection) {
				if (out.length > 0 && out[out.length - 1] !== "") {
					out.push("");
				}
				out.push("---", "");
			}
			threads.push({
				id: thread.id,
				filename: thread.filename,
				location: thread.location,
			});
			currentFile = thread.filename;
			awaitingAnchorFence = true;
			afterBlankOrHeader = true;
			hasThreadInSection = true;
			out.push(thread.naturalHeading);
			continue;
		}

		if (afterBlankOrHeader && line.startsWith("you: ")) {
			out.push(line.slice(5));
			afterBlankOrHeader = false;
			continue;
		}

		out.push(line);
		afterBlankOrHeader = line === "";
	}

	return {
		naturalMarkdown: out.join("\n").trim(),
		threads,
	};
}

/**
 * Finds a live Lumiere review prompt produced by `message_for_agent()` in Lumiere: the span
 * from its opening line to its versioned `<!-- lumiere:v1 {"repo":"..."} -->` trailer.
 * Text around that span is preserved, so a typed draft or a host envelope such as
 * `<hc from="t1">...</hc>` neither hides the prompt nor gets dropped.
 * Returns `undefined` for any normal user message.
 */
export function parseLumiereReviewPrompt(
	text: string,
	languageForPath: (filePath: string) => string | undefined = getLanguageFromPath,
): ParsedLumierePrompt | undefined {
	const normalized = text.replace(/\r\n/g, "\n");
	const trailerStart = normalized.lastIndexOf(`\n${REVIEW_TRAILER_PREFIX}`);
	if (trailerStart === -1) {
		return undefined;
	}
	const trailerJsonStart = trailerStart + 1 + REVIEW_TRAILER_PREFIX.length;
	const trailerJsonEnd = normalized.indexOf(REVIEW_TRAILER_SUFFIX, trailerJsonStart);
	// Lumiere appends to the input, so the delivered prompt is the one nearest the trailer.
	const promptStart = normalized.lastIndexOf(REVIEW_PROMPT_START, trailerStart);
	if (trailerJsonEnd === -1 || promptStart === -1) {
		return undefined;
	}
	const trailingText = normalized.slice(trailerJsonEnd + REVIEW_TRAILER_SUFFIX.length);
	if (!REVIEW_TRAILING_TEXT_PATTERN.test(trailingText)) {
		return undefined;
	}

	let repoPath: string;
	try {
		const parsed = JSON.parse(normalized.slice(trailerJsonStart, trailerJsonEnd)) as { repo?: unknown };
		if (typeof parsed?.repo !== "string" || parsed.repo.length === 0) {
			return undefined;
		}
		repoPath = parsed.repo;
	} catch {
		return undefined;
	}

	const leadingText = normalized.slice(0, promptStart);
	const bodyWithoutTrailer = normalized.slice(promptStart, trailerStart).trimEnd();
	const separatorIndex = bodyWithoutTrailer.indexOf("\n\n");
	if (separatorIndex === -1) {
		return undefined;
	}

	const header = bodyWithoutTrailer.slice(0, separatorIndex);
	const commentsMarkdown = bodyWithoutTrailer.slice(separatorIndex + 2);
	const extraHeaderLines = header
		.split("\n")
		.slice(3)
		.filter((line) => line.length > 0);

	const formatted = formatNaturalReviewMarkdown(commentsMarkdown, languageForPath);
	const draft = leadingText.trim();
	return {
		repoPath,
		leadingText,
		trailingText: trailingText.trimEnd(),
		extraHeaderLines,
		bodyWithoutTrailer,
		commentsMarkdown,
		naturalMarkdown: draft ? `${draft}\n\n${formatted.naturalMarkdown}` : formatted.naturalMarkdown,
		threads: formatted.threads,
	};
}

/**
 * Rewrites the LLM-facing reply instruction lines so the model calls the structured
 * `lumiere_reply` tool instead of `bash`, preserving any extra Rust-owned header lines
 * (such as `Earlier comments of a thread: ...`) and the thread payload verbatim.
 */
export function buildToolPromptContent(parsed: ParsedLumierePrompt): string {
	const extra =
		parsed.extraHeaderLines.length > 0 ? `\n${parsed.extraHeaderLines.join("\n")}` : "";
	return (
		`Lumiere review comments. Answer each thread below by calling the \`${LUMIERE_REPLY_TOOL_NAME}\` tool ` +
		`with \`thread_id\`, \`repo\` ('${parsed.repoPath}'), and \`body\` (your Markdown reply).\n` +
		`Reply ONLY via that tool (whether you agree and what you would change). ` +
		`Do not answer or summarize in chat; at most write "Replied." ` +
		`Edit code only after I approve in that thread.${extra}\n\n` +
		parsed.commentsMarkdown
	);
}

export function isLumiereDisplayMode(value: string): value is LumiereDisplayMode {
	return value === "natural" || value === "raw" || value === "off";
}

function nextDisplayMode(mode: LumiereDisplayMode): LumiereDisplayMode {
	const index = LUMIERE_DISPLAY_MODES.indexOf(mode);
	return LUMIERE_DISPLAY_MODES[(index + 1) % LUMIERE_DISPLAY_MODES.length] ?? DEFAULT_DISPLAY_MODE;
}

function toolBgToken(isPartial: boolean, isError: boolean): "toolPendingBg" | "toolErrorBg" | "toolSuccessBg" {
	if (isPartial) return "toolPendingBg";
	if (isError) return "toolErrorBg";
	return "toolSuccessBg";
}

function getMessageText(content: string | Array<{ type: string; text?: string }>): string {
	if (typeof content === "string") return content;
	return content
		.filter((part): part is { type: "text"; text: string } => part.type === "text" && typeof part.text === "string")
		.map((part) => part.text)
		.join("\n");
}

function getToolResultText(result: AgentToolResult<unknown>): string {
	return result.content
		.filter((part): part is { type: "text"; text: string } => part.type === "text" && typeof part.text === "string")
		.map((part) => part.text)
		.join("\n")
		.trim();
}

function formatDurationMs(durationMs: number | undefined): string {
	if (durationMs === undefined || !Number.isFinite(durationMs)) return "";
	if (durationMs < 1000) return `${Math.round(durationMs)}ms`;
	return `${(durationMs / 1000).toFixed(1)}s`;
}

function sanitizeCliOutput(raw: string): string {
	return raw.replace(ANSI_STYLE_PATTERN, "").replace(/\r/g, "").trim();
}

function sanitizeCliError(raw: string): string {
	return sanitizeCliOutput(raw).replace(/^error:\s*/i, "");
}

function sanitizeDisplayText(raw: string): string {
	return raw.replace(ANSI_CSI_PATTERN, "").replace(CONTROL_CHAR_PATTERN, "");
}

function formatThreadLocation(reply: ThreadReplyJson): string {
	const safeFile = sanitizeDisplayText(reply.file);
	if (reply.start_line === null) {
		return safeFile;
	}
	const lineDisplay =
		reply.end_line === null || reply.end_line === reply.start_line
			? `:${reply.start_line}`
			: `:${reply.start_line}-${reply.end_line}`;
	const sideSuffix = reply.side === "old" ? " (old)" : "";
	return `${safeFile}${lineDisplay}${sideSuffix}`;
}

function parseReplyJson(stdout: string): ThreadReplyJson {
	let parsed: unknown;
	try {
		parsed = JSON.parse(stdout);
	} catch {
		throw new Error("Invalid JSON response from `lumiere thread reply --json`.");
	}
	if (!parsed || typeof parsed !== "object") {
		throw new Error("Unexpected JSON payload from `lumiere thread reply --json`.");
	}
	const record = parsed as Record<string, unknown>;
	const id = record.id;
	const file = record.file;
	const side = record.side;
	const startLine = record.start_line;
	const endLine = record.end_line;
	if (
		typeof id !== "string" ||
		typeof file !== "string" ||
		(side !== null && side !== "old" && side !== "new") ||
		(startLine !== null && typeof startLine !== "number") ||
		(endLine !== null && typeof endLine !== "number")
	) {
		throw new Error("Unexpected JSON schema from `lumiere thread reply --json`.");
	}
	return {
		id,
		file,
		side,
		start_line: startLine,
		end_line: endLine,
	};
}

/**
 * Per-component line cache keyed by `(width, mode, revision)`.
 * Returning the cached `string[]` reference lets `@earendil-works/pi-tui`'s
 * `renderChildLines()` skip copying lines across every ancestor container on scroll.
 */
abstract class CachedModeComponent implements Component {
	private readonly getMode: () => LumiereDisplayMode;
	private cachedWidth = -1;
	private cachedMode: LumiereDisplayMode | undefined;
	private cachedRevision = -1;
	private cachedLines: readonly string[] | undefined;
	protected revision = 0;

	constructor(getMode: () => LumiereDisplayMode) {
		this.getMode = getMode;
	}

	protected abstract renderUncached(width: number, mode: LumiereDisplayMode): readonly string[];

	protected markDirty(): void {
		this.revision += 1;
		this.cachedLines = undefined;
	}

	invalidate(): void {
		this.cachedLines = undefined;
	}

	render(width: number): readonly string[] {
		const mode = this.getMode();
		if (
			this.cachedLines !== undefined &&
			this.cachedWidth === width &&
			this.cachedMode === mode &&
			this.cachedRevision === this.revision
		) {
			return this.cachedLines;
		}
		const lines = this.renderUncached(width, mode);
		this.cachedWidth = width;
		this.cachedMode = mode;
		this.cachedRevision = this.revision;
		this.cachedLines = lines;
		return lines;
	}
}

class LumiereReviewMessageComponent extends CachedModeComponent {
	private readonly naturalMarkdown: string;
	private readonly draft: string;
	private readonly rawContent: string;
	private readonly outputPad: number;
	private readonly theme: Theme;
	private naturalMarkdownComponent: Markdown | undefined;
	private draftComponent: Markdown | undefined;
	private rawBoxComponent: Box | undefined;

	constructor(
		getMode: () => LumiereDisplayMode,
		naturalMarkdown: string,
		draft: string,
		rawContent: string,
		outputPad: number,
		theme: Theme,
	) {
		super(getMode);
		this.naturalMarkdown = naturalMarkdown;
		this.draft = draft;
		this.rawContent = rawContent;
		this.outputPad = outputPad;
		this.theme = theme;
	}

	invalidate(): void {
		super.invalidate();
		this.naturalMarkdownComponent = undefined;
		this.draftComponent = undefined;
		this.rawBoxComponent = undefined;
	}

	private userMarkdown(markdown: string): Markdown {
		return new Markdown(
			markdown,
			this.outputPad,
			1,
			getMarkdownTheme(),
			{
				color: (content) => this.theme.fg("userMessageText", content),
				bgColor: (content) => this.theme.bg("userMessageBg", content),
			},
			{
				preserveOrderedListMarkers: true,
				preserveBackslashEscapes: true,
			},
		);
	}

	protected renderUncached(width: number, mode: LumiereDisplayMode): readonly string[] {
		if (mode === "off") {
			if (!this.draft) {
				return [];
			}
			this.draftComponent ??= this.userMarkdown(this.draft);
			return this.draftComponent.render(width);
		}
		if (mode === "natural") {
			this.naturalMarkdownComponent ??= this.userMarkdown(this.naturalMarkdown);
			return this.naturalMarkdownComponent.render(width);
		}
		if (!this.rawBoxComponent) {
			const box = new Box(this.outputPad, 1, (text) => this.theme.bg("customMessageBg", text));
			const label = this.theme.fg("customMessageLabel", this.theme.bold("[lumiere]"));
			box.addChild(new Text(label, 0, 0));
			box.addChild(new Spacer(1));
			box.addChild(
				new Markdown(this.rawContent, 0, 0, getMarkdownTheme(), {
					color: (content) => this.theme.fg("customMessageText", content),
				}),
			);
			this.rawBoxComponent = box;
		}
		return this.rawBoxComponent.render(width);
	}
}

interface ReplyCallSnapshot {
	threadId: string;
	repo: string | undefined;
	body: string;
	location: string | undefined;
	expanded: boolean;
	isPartial: boolean;
	isError: boolean;
	outputPad: number;
	theme: Theme;
}

class LumiereReplyCallComponent extends CachedModeComponent {
	private snapshot: ReplyCallSnapshot;
	private naturalMarkdown: Markdown | undefined;
	private naturalBodyText: string | undefined;

	constructor(getMode: () => LumiereDisplayMode, initial: ReplyCallSnapshot) {
		super(getMode);
		this.snapshot = initial;
	}

	update(next: ReplyCallSnapshot): void {
		const prev = this.snapshot;
		if (
			prev.threadId === next.threadId &&
			prev.repo === next.repo &&
			prev.body === next.body &&
			prev.location === next.location &&
			prev.expanded === next.expanded &&
			prev.isPartial === next.isPartial &&
			prev.isError === next.isError &&
			prev.outputPad === next.outputPad &&
			prev.theme === next.theme
		) {
			return;
		}
		if (prev.outputPad !== next.outputPad || prev.theme !== next.theme) {
			this.naturalMarkdown = undefined;
			this.naturalBodyText = undefined;
		}
		this.snapshot = next;
		this.markDirty();
	}

	invalidate(): void {
		super.invalidate();
		this.naturalMarkdown = undefined;
		this.naturalBodyText = undefined;
	}

	private renderNatural(width: number): readonly string[] {
		const { body, location, threadId, outputPad, theme } = this.snapshot;
		const trimmedBody = body.trim();
		const targetLabel = location ?? (threadId ? `thread ${threadId}` : "Lumiere thread");

		if (!trimmedBody) {
			const pending = new Text(theme.fg("muted", `↳ Replying to ${targetLabel}…`), outputPad, 0);
			return pending.render(width);
		}

		const container = new Container();
		container.addChild(new Text(theme.fg("muted", `↳ ${targetLabel}`), outputPad, 0));
		if (!this.naturalMarkdown) {
			this.naturalMarkdown = new Markdown(trimmedBody, outputPad, 0, getMarkdownTheme());
			this.naturalBodyText = trimmedBody;
		} else if (this.naturalBodyText !== trimmedBody) {
			this.naturalMarkdown.setText(trimmedBody);
			this.naturalBodyText = trimmedBody;
		}
		container.addChild(this.naturalMarkdown);
		return container.render(width);
	}

	private renderRaw(width: number): readonly string[] {
		const { threadId, repo, body, expanded, isPartial, isError, outputPad, theme } = this.snapshot;
		const bgToken = toolBgToken(isPartial, isError);
		const box = new Box(outputPad, isPartial ? 1 : 0, (text) => theme.bg(bgToken, text));
		if (!isPartial) {
			box.addChild(new Text("", 0, 0));
		}

		let title = theme.fg("toolTitle", theme.bold(`${LUMIERE_REPLY_TOOL_NAME} `));
		title += theme.fg("accent", threadId || "...");
		if (repo) {
			title += theme.fg("muted", ` (${repo})`);
		}
		box.addChild(new Text(title, 0, 0));

		const trimmedBody = body.trim();
		if (trimmedBody) {
			const bodyLines = trimmedBody.split("\n");
			const shown = expanded ? bodyLines : bodyLines.slice(0, MAX_RAW_BODY_PREVIEW_LINES);
			const remaining = bodyLines.length - shown.length;
			let preview = shown.map((line) => theme.fg("toolOutput", line)).join("\n");
			if (remaining > 0) {
				preview += `\n${theme.fg("muted", `... (${remaining} more lines)`)}`;
			}
			box.addChild(new Text(`\n${preview}`, 0, 0));
		}
		return box.render(width);
	}

	protected renderUncached(width: number, mode: LumiereDisplayMode): readonly string[] {
		if (mode === "off") {
			return [];
		}
		if (mode === "natural") {
			return this.renderNatural(width);
		}
		return this.renderRaw(width);
	}
}

interface ReplyResultSnapshot {
	outputText: string;
	isError: boolean;
	isPartial: boolean;
	durationMs: number | undefined;
	outputPad: number;
	theme: Theme;
}

class LumiereReplyResultComponent extends CachedModeComponent {
	private snapshot: ReplyResultSnapshot;

	constructor(getMode: () => LumiereDisplayMode, initial: ReplyResultSnapshot) {
		super(getMode);
		this.snapshot = initial;
	}

	update(next: ReplyResultSnapshot): void {
		const prev = this.snapshot;
		if (
			prev.outputText === next.outputText &&
			prev.isError === next.isError &&
			prev.isPartial === next.isPartial &&
			prev.durationMs === next.durationMs &&
			prev.outputPad === next.outputPad &&
			prev.theme === next.theme
		) {
			return;
		}
		this.snapshot = next;
		this.markDirty();
	}

	protected renderUncached(width: number, mode: LumiereDisplayMode): readonly string[] {
		const { outputText, isError, isPartial, durationMs, outputPad, theme } = this.snapshot;

		if (isError) {
			const message = outputText || "Failed to post Lumiere reply.";
			if (mode === "raw") {
				const box = new Box(outputPad, 0, (text) => theme.bg("toolErrorBg", text));
				box.addChild(new Text(`\n${theme.fg("error", message)}`, 0, 0));
				box.addChild(new Text("", 0, 0));
				return box.render(width);
			}
			return new Text(theme.fg("error", `Lumiere reply failed: ${message}`), outputPad, 0).render(width);
		}

		if (mode !== "raw") {
			return [];
		}

		const bgToken = toolBgToken(isPartial, false);
		const box = new Box(outputPad, 0, (text) => theme.bg(bgToken, text));
		const duration = formatDurationMs(durationMs);
		const suffix = duration ? theme.fg("muted", ` (${duration})`) : "";
		if (outputText) {
			box.addChild(new Text(`\n${theme.fg("muted", outputText)}${suffix}`, 0, 0));
		} else if (duration) {
			box.addChild(new Text(`\n${theme.fg("muted", duration)}`, 0, 0));
		}
		box.addChild(new Text("", 0, 0));
		return box.render(width);
	}
}

export interface ReviewDisplayController {
	getMode(): LumiereDisplayMode;
	setMode(mode: LumiereDisplayMode, ctx: ExtensionContext): void;
	cycleMode(ctx: ExtensionContext): LumiereDisplayMode;
	sendStandaloneReview(
		reviewPrompt: string,
		annotations: string,
		options?: { deliverAs?: "steer" | "followUp" },
	): void;
}

/**
 * Registers Lumiere transcript rendering (`natural` / `raw` / `off`), input interception,
 * and the `lumiere_reply` tool on `pi`.
 */
export function registerLumiereReviewDisplay(
	pi: ExtensionAPI,
	lumiereBin: string,
): ReviewDisplayController {
	let displayMode: LumiereDisplayMode = DEFAULT_DISPLAY_MODE;
	const threadLocations = new Map<string, string>();
	const toolInvalidators = new Map<string, () => void>();

	const recordThreads = (threads: ParsedThreadMeta[] | undefined) => {
		if (!threads) return;
		for (const thread of threads) {
			threadLocations.set(thread.id, thread.location);
		}
	};

	const restoreSessionState = (ctx: ExtensionContext) => {
		displayMode = DEFAULT_DISPLAY_MODE;
		threadLocations.clear();
		toolInvalidators.clear();

		for (const entry of ctx.sessionManager.getBranch()) {
			if (entry.type === "custom" && entry.customType === LUMIERE_DISPLAY_ENTRY_TYPE) {
				const mode = (entry.data as { mode?: string } | undefined)?.mode;
				if (mode && isLumiereDisplayMode(mode)) {
					displayMode = mode;
				}
			} else if (entry.type === "custom_message" && entry.customType === LUMIERE_REVIEW_MESSAGE_TYPE) {
				const details = entry.details as Partial<LumiereReviewDetails> | undefined;
				recordThreads(details?.threads);
			} else if (entry.type === "message") {
				const message = entry.message as
					| { role?: string; toolName?: string; details?: Partial<LumiereReplyDetails> }
					| undefined;
				if (
					message?.role === "toolResult" &&
					message.toolName === LUMIERE_REPLY_TOOL_NAME &&
					message.details?.threadId &&
					message.details?.location
				) {
					threadLocations.set(message.details.threadId, message.details.location);
				}
			}
		}
	};

	const invalidateTranscript = () => {
		for (const [toolCallId, invalidate] of toolInvalidators) {
			try {
				invalidate();
			} catch {
				toolInvalidators.delete(toolCallId);
			}
		}
	};

	pi.on("session_start", (_event, ctx) => {
		restoreSessionState(ctx);
	});

	pi.on("session_tree", (_event, ctx) => {
		restoreSessionState(ctx);
	});

	pi.on("session_shutdown", () => {
		toolInvalidators.clear();
	});

	pi.on("input", (event) => {
		const parsed = parseLumiereReviewPrompt(event.text);
		if (!parsed) {
			return { action: "continue" };
		}

		recordThreads(parsed.threads);

		const useReplyTool = pi.getActiveTools().includes(LUMIERE_REPLY_TOOL_NAME);
		const prompt = useReplyTool ? buildToolPromptContent(parsed) : parsed.bodyWithoutTrailer;
		const llmText = `${parsed.leadingText}${prompt}${parsed.trailingText}`;
		const content =
			event.images && event.images.length > 0
				? [{ type: "text" as const, text: llmText }, ...event.images]
				: llmText;

		const details: LumiereReviewDetails = {
			rawContent: llmText,
			naturalMarkdown: parsed.naturalMarkdown,
			draft: parsed.leadingText.trim(),
			repoPath: parsed.repoPath,
			threads: parsed.threads,
		};

		pi.sendMessage(
			{
				customType: LUMIERE_REVIEW_MESSAGE_TYPE,
				content,
				display: true,
				details,
			},
			event.streamingBehavior
				? { triggerTurn: true, deliverAs: event.streamingBehavior }
				: { triggerTurn: true },
		);
		return { action: "handled" };
	});

	pi.registerMessageRenderer<LumiereReviewDetails>(
		LUMIERE_REVIEW_MESSAGE_TYPE,
		(message, options, theme) => {
			const rawContent = message.details?.rawContent ?? getMessageText(message.content);
			const naturalMarkdown =
				message.details?.naturalMarkdown ?? formatNaturalReviewMarkdown(rawContent).naturalMarkdown;
			return new LumiereReviewMessageComponent(
				() => displayMode,
				naturalMarkdown,
				message.details?.draft ?? "",
				rawContent,
				options.outputPad,
				theme,
			);
		},
	);

	pi.registerTool<typeof LUMIERE_REPLY_PARAMETERS, LumiereReplyDetails>({
		name: LUMIERE_REPLY_TOOL_NAME,
		label: "Lumiere Reply",
		description:
			"Post a Markdown reply to a Lumiere review thread. Use this instead of running `lumiere thread reply` via bash when answering Lumiere review comments.",
		parameters: LUMIERE_REPLY_PARAMETERS,
		annotations: {
			readOnlyHint: false,
			destructiveHint: false,
			idempotentHint: false,
			openWorldHint: false,
		},
		renderShell: "self",
		async execute(_toolCallId, params, signal, _onUpdate, ctx) {
			const repo = params.repo?.trim() || ctx.cwd;
			const args = [
				"thread",
				"reply",
				params.thread_id,
				`--repo=${repo}`,
				"--author",
				"pi",
				`--body=${params.body}`,
				"--json",
			];
			const execResult = await pi.exec(lumiereBin, args, signal ? { cwd: ctx.cwd, signal } : { cwd: ctx.cwd });
			const stdout = sanitizeCliOutput(execResult.stdout);
			const stderr = sanitizeCliError(execResult.stderr);

			if (execResult.code !== 0) {
				const reason = stderr || sanitizeCliError(stdout) || `${lumiereBin} exited with status ${execResult.code}`;
				throw new Error(reason);
			}

			const reply = parseReplyJson(stdout);
			const location = formatThreadLocation(reply);
			const safeId = sanitizeDisplayText(reply.id);
			threadLocations.set(reply.id, location);

			const details: LumiereReplyDetails = {
				threadId: params.thread_id,
				repo,
				body: params.body,
				location,
			};
			return {
				content: [{ type: "text", text: `Replied to thread ${safeId} on ${location}.` }],
				details,
			};
		},
		renderCall(args, theme, context) {
			toolInvalidators.set(context.toolCallId, context.invalidate);
			const threadId = typeof args?.thread_id === "string" ? args.thread_id : "";
			const body = typeof args?.body === "string" ? args.body : "";
			const repo = typeof args?.repo === "string" ? args.repo : undefined;
			const location = threadId ? threadLocations.get(threadId) : undefined;
			const snapshot: ReplyCallSnapshot = {
				threadId,
				repo,
				body,
				location,
				expanded: context.expanded,
				isPartial: context.isPartial,
				isError: context.isError,
				outputPad: context.outputPad,
				theme,
			};
			if (context.lastComponent instanceof LumiereReplyCallComponent) {
				context.lastComponent.update(snapshot);
				return context.lastComponent;
			}
			return new LumiereReplyCallComponent(() => displayMode, snapshot);
		},
		renderResult(result, options: ToolRenderResultOptions, theme: Theme, context) {
			toolInvalidators.set(context.toolCallId, context.invalidate);
			if (result.details?.threadId && result.details?.location) {
				threadLocations.set(result.details.threadId, result.details.location);
			}
			const snapshot: ReplyResultSnapshot = {
				outputText: getToolResultText(result),
				isError: context.isError,
				isPartial: options.isPartial,
				durationMs: context.durationMs,
				outputPad: context.outputPad,
				theme,
			};
			if (context.lastComponent instanceof LumiereReplyResultComponent) {
				context.lastComponent.update(snapshot);
				return context.lastComponent;
			}
			return new LumiereReplyResultComponent(() => displayMode, snapshot);
		},
	});

	const setMode = (mode: LumiereDisplayMode, ctx: ExtensionContext) => {
		displayMode = mode;
		pi.appendEntry(LUMIERE_DISPLAY_ENTRY_TYPE, { mode });
		invalidateTranscript();
		ctx.ui.notify(`Lumiere display: ${mode}`, "info");
	};

	const cycleMode = (ctx: ExtensionContext): LumiereDisplayMode => {
		const next = nextDisplayMode(displayMode);
		setMode(next, ctx);
		return next;
	};

	const sendStandaloneReview = (
		reviewPrompt: string,
		annotations: string,
		options?: { deliverAs?: "steer" | "followUp" },
	) => {
		const rawContent = `${reviewPrompt}\n\n${annotations}`;
		const { naturalMarkdown, threads } = formatNaturalReviewMarkdown(annotations);
		recordThreads(threads);
		const details: LumiereReviewDetails = {
			rawContent,
			naturalMarkdown,
			threads,
		};
		pi.sendMessage(
			{
				customType: LUMIERE_REVIEW_MESSAGE_TYPE,
				content: rawContent,
				display: true,
				details,
			},
			options?.deliverAs ? { triggerTurn: true, deliverAs: options.deliverAs } : { triggerTurn: true },
		);
	};

	return {
		getMode: () => displayMode,
		setMode,
		cycleMode,
		sendStandaloneReview,
	};
}
