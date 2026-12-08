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
	ToolRenderContext,
	ToolRenderResultOptions,
} from "@earendil-works/pi-coding-agent";
import { getLanguageFromPath, getMarkdownTheme } from "@earendil-works/pi-coding-agent";
import { Box, type Component, Container, Markdown, Spacer, Text } from "@earendil-works/pi-tui";
import { Type } from "typebox";

export type LumiereDisplayMode = "natural" | "raw" | "off";

export const LUMIERE_DISPLAY_MODES: readonly LumiereDisplayMode[] = ["natural", "raw", "off"];
export const DEFAULT_DISPLAY_MODE: LumiereDisplayMode = "natural";
export const LUMIERE_REVIEW_MESSAGE_TYPE = "lumiere-review";
export const LUMIERE_DISPLAY_ENTRY_TYPE = "lumiere-display";
export const LUMIERE_REPLY_TOOL_NAME = "lumiere_reply";

const LIVE_PROMPT_PREFIX = "Lumiere review comments. Answer each thread below with:\n";
const REPLY_LINE_PATTERN =
	/^(?:'((?:[^'\\]|'\\''|\\.)+)'|(\S+))\s+thread\s+reply\s+<thread-id>\s+--repo\s+'((?:[^']|'\\'')*)'(?:\s+--author\s+(?:'((?:[^']|'\\'')*)'|(\S+)))?\s+--body\s+'<reply>'$/;
const EARLIER_COMMENTS_PATTERN = /(Earlier comments of a thread:.*)$/;
const THREAD_HEADER_PATTERN = /^## Thread ([a-zA-Z0-9_-]+) · (.+)$/;
const REPO_HEADER_PATTERN = /^# Repository: (.+?) \((.+)\)$/;
const LINE_REF_PATTERN = /^(.+?)\s+(lines?\s+\d+(?:-\d+)?)\s+\((LEFT|RIGHT)\)$/;
const REPLY_STDOUT_PATTERN = /^Replied to thread (\S+) on (.+?)\.?$/;
const MAX_RAW_BODY_PREVIEW_LINES = 6;

export interface ParsedThreadMeta {
	id: string;
	filename: string;
	location: string;
}

export interface LumiereReviewDetails {
	rawContent: string;
	naturalMarkdown: string;
	repoPath?: string;
	lumiereBin?: string;
	threads: ParsedThreadMeta[];
}

export interface ParsedLumierePrompt {
	lumiereBin: string;
	repoPath: string;
	author?: string;
	earlierCommentsHint?: string;
	commentsMarkdown: string;
	naturalMarkdown: string;
	threads: ParsedThreadMeta[];
}

export interface LumiereReplyDetails {
	threadId: string;
	repo: string;
	body: string;
	location?: string;
}

interface LumiereReplyParams {
	thread_id: string;
	body: string;
	repo?: string;
}

function unescapeSingleQuoted(value: string): string {
	return value.replace(/'\\''/g, "'");
}

function parseThreadHeader(rawHeader: string): {
	id: string;
	filename: string;
	location: string;
	naturalHeading: string;
} | undefined {
	const match = THREAD_HEADER_PATTERN.exec(rawHeader);
	if (!match) return undefined;
	const id = match[1];
	const parts = match[2].split(" · ");
	const targetPart = parts[0] ?? "";
	const flags = parts.slice(1);

	let filename = targetPart;
	let lineDisplay = "";
	let sideSuffix = "";

	const lineMatch = LINE_REF_PATTERN.exec(targetPart);
	if (lineMatch) {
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

function isClosingAnchorFence(lines: string[], index: number): boolean {
	if (lines[index] !== "```") return false;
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
	let inAnchorCode = false;
	let afterBlankOrHeader = true;

	for (let i = 0; i < lines.length; i++) {
		const line = lines[i];

		if (inAnchorCode) {
			out.push(line);
			if (isClosingAnchorFence(lines, i)) {
				inAnchorCode = false;
			}
			continue;
		}

		if (awaitingAnchorFence) {
			if (line === "") {
				out.push(line);
				continue;
			}
			awaitingAnchorFence = false;
			if (line === "```") {
				const lang = currentFile ? languageForPath(currentFile) ?? "" : "";
				out.push(`\`\`\`${lang}`);
				inAnchorCode = true;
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
			continue;
		}

		const thread = parseThreadHeader(line);
		if (thread) {
			if (threads.length > 0) {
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
 * Parses a live Lumiere review prompt produced by `message_for_agent()` in Lumiere.
 * Returns `undefined` for any normal user message (O(1) prefix rejection).
 */
export function parseLumiereReviewPrompt(
	text: string,
	languageForPath: (filePath: string) => string | undefined = getLanguageFromPath,
): ParsedLumierePrompt | undefined {
	if (!text.startsWith(LIVE_PROMPT_PREFIX)) {
		return undefined;
	}

	const separatorIndex = text.indexOf("\n\n");
	if (separatorIndex === -1) {
		return undefined;
	}

	const header = text.slice(0, separatorIndex);
	const commentsMarkdown = text.slice(separatorIndex + 2);
	const headerLines = header.split("\n");
	if (headerLines.length < 2) {
		return undefined;
	}

	const replyMatch = REPLY_LINE_PATTERN.exec(headerLines[1].trim());
	if (!replyMatch) {
		return undefined;
	}

	const lumiereBin = replyMatch[1] ? unescapeSingleQuoted(replyMatch[1]) : replyMatch[2];
	const repoPath = unescapeSingleQuoted(replyMatch[3]);
	const author = replyMatch[4] ? unescapeSingleQuoted(replyMatch[4]) : replyMatch[5];
	const guidanceLine = headerLines.slice(2).join(" ");
	const earlierMatch = EARLIER_COMMENTS_PATTERN.exec(guidanceLine);
	const earlierCommentsHint = earlierMatch ? earlierMatch[1].trim() : undefined;

	const { naturalMarkdown, threads } = formatNaturalReviewMarkdown(commentsMarkdown, languageForPath);
	return {
		lumiereBin,
		repoPath,
		author,
		earlierCommentsHint,
		commentsMarkdown,
		naturalMarkdown,
		threads,
	};
}

/**
 * Rewrites the LLM-facing instruction block so the model calls the structured
 * `lumiere_reply` tool instead of `bash`, while keeping the thread payload verbatim.
 */
export function buildToolPromptContent(parsed: ParsedLumierePrompt): string {
	const earlier = parsed.earlierCommentsHint ? ` ${parsed.earlierCommentsHint}` : "";
	return (
		`Lumiere review comments. Answer each thread below by calling the \`${LUMIERE_REPLY_TOOL_NAME}\` tool ` +
		`with \`thread_id\`, \`repo\` ('${parsed.repoPath}'), and \`body\` (your Markdown reply).\n` +
		`Reply in the thread first, saying whether you agree and what you would change. ` +
		`That tool call is your whole answer: write nothing after it. ` +
		`Edit code only after I approve in that thread.${earlier}\n\n` +
		parsed.commentsMarkdown
	);
}

export function isLumiereDisplayMode(value: string): value is LumiereDisplayMode {
	return value === "natural" || value === "raw" || value === "off";
}

export function nextDisplayMode(mode: LumiereDisplayMode): LumiereDisplayMode {
	const index = LUMIERE_DISPLAY_MODES.indexOf(mode);
	return LUMIERE_DISPLAY_MODES[(index + 1) % LUMIERE_DISPLAY_MODES.length];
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

function parseLocationFromReplyStdout(stdout: string): string | undefined {
	const match = REPLY_STDOUT_PATTERN.exec(stdout.trim());
	return match?.[2];
}

/**
 * Per-component line cache keyed by `(width, mode, expanded, revision)`.
 * Returning the cached `string[]` reference lets `@earendil-works/pi-tui`'s
 * `renderChildLines()` skip copying lines across every ancestor container on scroll.
 */
abstract class CachedModeComponent implements Component {
	private readonly getMode: () => LumiereDisplayMode;
	private cachedWidth = -1;
	private cachedMode: LumiereDisplayMode | undefined;
	private cachedExpanded: boolean | undefined;
	private cachedRevision = -1;
	private cachedLines: string[] | undefined;
	protected revision = 0;

	constructor(getMode: () => LumiereDisplayMode) {
		this.getMode = getMode;
	}

	protected abstract isExpanded(): boolean;
	protected abstract renderUncached(width: number, mode: LumiereDisplayMode, expanded: boolean): string[];

	protected markDirty(): void {
		this.revision += 1;
		this.cachedLines = undefined;
	}

	invalidate(): void {
		this.cachedLines = undefined;
	}

	render(width: number): string[] {
		const mode = this.getMode();
		const expanded = this.isExpanded();
		if (
			this.cachedLines !== undefined &&
			this.cachedWidth === width &&
			this.cachedMode === mode &&
			this.cachedExpanded === expanded &&
			this.cachedRevision === this.revision
		) {
			return this.cachedLines;
		}
		const lines = this.renderUncached(width, mode, expanded);
		this.cachedWidth = width;
		this.cachedMode = mode;
		this.cachedExpanded = expanded;
		this.cachedRevision = this.revision;
		this.cachedLines = lines;
		return lines;
	}
}

class LumiereReviewMessageComponent extends CachedModeComponent {
	private readonly naturalMarkdown: string;
	private readonly rawContent: string;
	private readonly expanded: boolean;
	private readonly outputPad: number;
	private readonly theme: Theme;
	private naturalMarkdownComponent: Markdown | undefined;
	private rawBoxComponent: Box | undefined;

	constructor(
		getMode: () => LumiereDisplayMode,
		naturalMarkdown: string,
		rawContent: string,
		expanded: boolean,
		outputPad: number,
		theme: Theme,
	) {
		super(getMode);
		this.naturalMarkdown = naturalMarkdown;
		this.rawContent = rawContent;
		this.expanded = expanded;
		this.outputPad = outputPad;
		this.theme = theme;
	}

	protected isExpanded(): boolean {
		return this.expanded;
	}

	invalidate(): void {
		super.invalidate();
		this.naturalMarkdownComponent = undefined;
		this.rawBoxComponent = undefined;
	}

	protected renderUncached(width: number, mode: LumiereDisplayMode): string[] {
		if (mode === "off") {
			return [];
		}
		if (mode === "natural") {
			this.naturalMarkdownComponent ??= new Markdown(
				this.naturalMarkdown,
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
	repo?: string;
	body: string;
	location?: string;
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

	protected isExpanded(): boolean {
		return this.snapshot.expanded;
	}

	private renderNatural(width: number): string[] {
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

	private renderRaw(width: number, expanded: boolean): string[] {
		const { threadId, repo, body, isPartial, isError, outputPad, theme } = this.snapshot;
		const bgToken = isPartial ? "toolPendingBg" : isError ? "toolErrorBg" : "toolSuccessBg";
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

	protected renderUncached(width: number, mode: LumiereDisplayMode, expanded: boolean): string[] {
		if (mode === "off") {
			return [];
		}
		if (mode === "natural") {
			return this.renderNatural(width);
		}
		return this.renderRaw(width, expanded);
	}
}

interface ReplyResultSnapshot {
	outputText: string;
	isError: boolean;
	isPartial: boolean;
	expanded: boolean;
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
			prev.expanded === next.expanded &&
			prev.durationMs === next.durationMs &&
			prev.outputPad === next.outputPad &&
			prev.theme === next.theme
		) {
			return;
		}
		this.snapshot = next;
		this.markDirty();
	}

	protected isExpanded(): boolean {
		return this.snapshot.expanded;
	}

	protected renderUncached(width: number, mode: LumiereDisplayMode): string[] {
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

		const bgToken = isPartial ? "toolPendingBg" : "toolSuccessBg";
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
	defaultLumiereBin: string,
): ReviewDisplayController {
	let displayMode: LumiereDisplayMode = DEFAULT_DISPLAY_MODE;
	let lastLumiereBin = defaultLumiereBin;
	const threadLocations = new Map<string, string>();
	const messageInvalidators = new Map<object, () => void>();
	const toolInvalidators = new Map<string, () => void>();

	const recordThreads = (threads: ParsedThreadMeta[] | undefined, lumiereBin?: string) => {
		if (lumiereBin) {
			lastLumiereBin = lumiereBin;
		}
		if (!threads) return;
		for (const thread of threads) {
			threadLocations.set(thread.id, thread.location);
		}
	};

	const restoreSessionState = (ctx: ExtensionContext) => {
		displayMode = DEFAULT_DISPLAY_MODE;
		lastLumiereBin = defaultLumiereBin;
		threadLocations.clear();
		messageInvalidators.clear();
		toolInvalidators.clear();

		for (const entry of ctx.sessionManager.getBranch()) {
			if (entry.type === "custom" && entry.customType === LUMIERE_DISPLAY_ENTRY_TYPE) {
				const mode = (entry.data as { mode?: string } | undefined)?.mode;
				if (mode && isLumiereDisplayMode(mode)) {
					displayMode = mode;
				}
			} else if (entry.type === "custom_message" && entry.customType === LUMIERE_REVIEW_MESSAGE_TYPE) {
				const details = entry.details as Partial<LumiereReviewDetails> | undefined;
				recordThreads(details?.threads, details?.lumiereBin);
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
		for (const [key, invalidate] of messageInvalidators) {
			try {
				invalidate();
			} catch {
				messageInvalidators.delete(key);
			}
		}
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
		messageInvalidators.clear();
		toolInvalidators.clear();
	});

	pi.on("input", (event) => {
		const parsed = parseLumiereReviewPrompt(event.text);
		if (!parsed) {
			return { action: "continue" };
		}

		recordThreads(parsed.threads, parsed.lumiereBin);

		const useReplyTool = pi.getActiveTools().includes(LUMIERE_REPLY_TOOL_NAME);
		const llmText = useReplyTool ? buildToolPromptContent(parsed) : event.text;
		const content =
			event.images && event.images.length > 0
				? [{ type: "text" as const, text: llmText }, ...event.images]
				: llmText;

		const details: LumiereReviewDetails = {
			rawContent: llmText,
			naturalMarkdown: parsed.naturalMarkdown,
			repoPath: parsed.repoPath,
			lumiereBin: parsed.lumiereBin,
			threads: parsed.threads,
		};

		pi.sendMessage(
			{
				customType: LUMIERE_REVIEW_MESSAGE_TYPE,
				content,
				display: true,
				details,
			},
			{
				triggerTurn: true,
				deliverAs: event.streamingBehavior,
			},
		);
		return { action: "handled" };
	});

	pi.registerMessageRenderer<LumiereReviewDetails>(
		LUMIERE_REVIEW_MESSAGE_TYPE,
		(message, options, theme) => {
			const rawContent = message.details?.rawContent ?? getMessageText(message.content);
			const naturalMarkdown =
				message.details?.naturalMarkdown ?? formatNaturalReviewMarkdown(rawContent).naturalMarkdown;
			const component = new LumiereReviewMessageComponent(
				() => displayMode,
				naturalMarkdown,
				rawContent,
				options.expanded,
				options.outputPad,
				theme,
			);
			messageInvalidators.set(message, () => component.invalidate());
			return component;
		},
	);

	pi.registerTool({
		name: LUMIERE_REPLY_TOOL_NAME,
		label: "Lumiere Reply",
		description:
			"Post a Markdown reply to a Lumiere review thread. Use this instead of running `lumiere thread reply` via bash when answering Lumiere review comments.",
		parameters: Type.Object({
			thread_id: Type.String({ description: "Lumiere thread ID to reply to (for example `cd21bcf3`)." }),
			body: Type.String({ description: "Markdown reply text to post in the thread." }),
			repo: Type.Optional(
				Type.String({
					description: "Repository or workspace path for the review (defaults to the current working directory).",
				}),
			),
		}),
		annotations: {
			readOnlyHint: false,
			destructiveHint: false,
			idempotentHint: false,
			openWorldHint: false,
		},
		renderShell: "self",
		async execute(_toolCallId, params: LumiereReplyParams, signal, _onUpdate, ctx) {
			const repo = params.repo?.trim() || ctx.cwd;
			const bin = lastLumiereBin || defaultLumiereBin;
			const args = [
				"thread",
				"reply",
				params.thread_id,
				`--repo=${repo}`,
				"--author",
				"pi",
				`--body=${params.body}`,
			];
			const execResult = await pi.exec(bin, args, { cwd: ctx.cwd, signal });
			const stdout = execResult.stdout.trim();
			const stderr = execResult.stderr.trim();

			if (execResult.code !== 0) {
				const reason = stderr || stdout || `${bin} exited with status ${execResult.code}`;
				throw new Error(reason);
			}

			const location =
				threadLocations.get(params.thread_id) ?? parseLocationFromReplyStdout(stdout);
			if (location) {
				threadLocations.set(params.thread_id, location);
			}

			const details: LumiereReplyDetails = {
				threadId: params.thread_id,
				repo,
				body: params.body,
				location,
			};
			return {
				content: [{ type: "text", text: stdout || `Replied to thread ${params.thread_id}.` }],
				details,
			};
		},
		renderCall(args: Partial<LumiereReplyParams>, theme: Theme, context: ToolRenderContext) {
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
		renderResult(
			result: AgentToolResult<LumiereReplyDetails>,
			options: ToolRenderResultOptions,
			theme: Theme,
			context: ToolRenderContext,
		) {
			toolInvalidators.set(context.toolCallId, context.invalidate);
			if (result.details?.threadId && result.details?.location) {
				threadLocations.set(result.details.threadId, result.details.location);
			}
			const snapshot: ReplyResultSnapshot = {
				outputText: getToolResultText(result),
				isError: context.isError,
				isPartial: options.isPartial,
				expanded: options.expanded,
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
			{
				triggerTurn: true,
				deliverAs: options?.deliverAs,
			},
		);
	};

	return {
		getMode: () => displayMode,
		setMode,
		cycleMode,
		sendStandaloneReview,
	};
}
