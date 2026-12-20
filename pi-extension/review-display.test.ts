import assert from "node:assert/strict";
import test from "node:test";
import type {
	ExtensionAPI,
	ExtensionContext,
	MessageRenderer,
	Theme,
	ToolDefinition,
} from "@earendil-works/pi-coding-agent";
import { initTheme, Theme as PiTheme } from "@earendil-works/pi-coding-agent";

type ToolRenderContext = Parameters<NonNullable<ToolDefinition["renderCall"]>>[2];
import {
	buildToolPromptContent,
	formatNaturalReviewMarkdown,
	LUMIERE_DISPLAY_ENTRY_TYPE,
	LUMIERE_REPLY_TOOL_NAME,
	LUMIERE_REVIEW_MESSAGE_TYPE,
	parseLumiereReviewPrompt,
	registerLumiereReviewDisplay,
} from "./review-display.ts";

// Initialize Pi's built-in theme once so getMarkdownTheme() works in tests.
initTheme("dark", false);

function createFakeTheme(): Theme {
	return {
		fg: (_color: string, text: string) => text,
		bg: (_color: string, text: string) => text,
		bold: (text: string) => text,
		italic: (text: string) => text,
		underline: (text: string) => text,
		strikethrough: (text: string) => text,
		inverse: (text: string) => text,
	} as unknown as PiTheme;
}

const SAMPLE_LIVE_PROMPT_BODY = [
	"Lumiere review comments. Answer each thread below with:",
	"lumiere thread reply <thread-id> --repo '/home/ubuntu/code/lumiere' --author pi --body '<reply>'",
	'Reply ONLY via that command (whether you agree and what you would change). Do not answer or summarize in chat; at most write "Replied." Edit code only after I approve in that thread.',
	"Earlier comments of a thread: lumiere thread show <thread-id> --repo '/home/ubuntu/code/lumiere'",
	"",
	"## Thread cd21bcf3 · src/ui/mod.rs lines 342-345 (RIGHT) · awaiting your reply",
	"",
	"````",
	"/// ```rust",
	"/// // you: keep literal inside code",
	"/// ProgramStatus::from_unread_count(self.state.unread_thread_count())",
	"/// ```",
	"````",
	"",
	"you: Can we simplify this?",
	"",
	"## Thread deadbeef · src/old.ts line 12 (LEFT) · outdated: the code under it changed",
	"",
	"you: Why was this removed?",
].join("\n");

const SAMPLE_LIVE_PROMPT = `${SAMPLE_LIVE_PROMPT_BODY}\n\n<!-- lumiere:v1 {"repo":"/home/ubuntu/code/lumiere"} -->`;

test("parseLumiereReviewPrompt parses versioned trailer, preserves embedded backtick fences, and passes through extra header lines", () => {
	assert.equal(parseLumiereReviewPrompt("Fix the bug in src/main.rs"), undefined);
	assert.equal(
		parseLumiereReviewPrompt(`${SAMPLE_LIVE_PROMPT_BODY}\n\n<!-- lumiere:v2 {"repo":"/tmp"} -->`),
		undefined,
	);
	assert.equal(
		parseLumiereReviewPrompt(`${SAMPLE_LIVE_PROMPT_BODY}\n\n<!-- lumiere:v1 not-json -->`),
		undefined,
	);
	assert.equal(
		parseLumiereReviewPrompt(`${SAMPLE_LIVE_PROMPT_BODY}\n\n<!-- lumiere:v1 {"repo":""} -->`),
		undefined,
	);

	const parsed = parseLumiereReviewPrompt(SAMPLE_LIVE_PROMPT);
	assert.ok(parsed);

	// A typed draft or a host envelope around the prompt is kept, not a reason to skip it.
	const drafted = parseLumiereReviewPrompt(`Wait, also check auth ${SAMPLE_LIVE_PROMPT}`);
	assert.ok(drafted);
	assert.equal(drafted.leadingText, "Wait, also check auth ");
	assert.equal(drafted.bodyWithoutTrailer, SAMPLE_LIVE_PROMPT_BODY);
	assert.ok(drafted.naturalMarkdown.startsWith("Wait, also check auth\n\n**src/ui/mod.rs:342-345**"));
	// An older prompt quoted in the draft stays draft text; only the delivered prompt is parsed.
	const quotedOld = `Old one:\n${SAMPLE_LIVE_PROMPT.replaceAll("cd21bcf3", "0ldthread")}\n\n`;
	const afterQuote = parseLumiereReviewPrompt(`${quotedOld}${SAMPLE_LIVE_PROMPT}`);
	assert.ok(afterQuote);
	assert.equal(afterQuote.leadingText, quotedOld);
	assert.deepEqual(afterQuote.threads, parsed.threads);
	const enveloped = parseLumiereReviewPrompt(`<hc from="t19">${SAMPLE_LIVE_PROMPT}</hc>\n`);
	assert.ok(enveloped);
	assert.equal(enveloped.leadingText, '<hc from="t19">');
	assert.equal(enveloped.trailingText, "</hc>");
	assert.deepEqual(enveloped.threads, parsed.threads);
	// A fenced copy of a prompt is a quote, not a delivery.
	assert.equal(
		parseLumiereReviewPrompt(`Why was this raw?\n\n\`\`\`\`\`\n${SAMPLE_LIVE_PROMPT}\n\`\`\`\`\``),
		undefined,
	);
	assert.deepEqual(
		parseLumiereReviewPrompt(`${SAMPLE_LIVE_PROMPT.replace(/\n/g, "\r\n")}\r\n`),
		parsed,
	);
	assert.equal(parsed.repoPath, "/home/ubuntu/code/lumiere");
	assert.deepEqual(parsed.extraHeaderLines, [
		"Earlier comments of a thread: lumiere thread show <thread-id> --repo '/home/ubuntu/code/lumiere'",
	]);
	assert.equal(parsed.bodyWithoutTrailer, SAMPLE_LIVE_PROMPT_BODY);
	assert.deepEqual(parsed.threads, [
		{ id: "cd21bcf3", filename: "src/ui/mod.rs", location: "src/ui/mod.rs:342-345" },
		{ id: "deadbeef", filename: "src/old.ts", location: "src/old.ts:12 (old)" },
	]);

	// Natural markdown strips boilerplate, earlier-comments line, and trailer; preserves dynamic 4-backtick fences with embedded ```.
	assert.ok(!parsed.naturalMarkdown.includes("Answer each thread below"));
	assert.ok(!parsed.naturalMarkdown.includes("Earlier comments of a thread"));
	assert.ok(!parsed.naturalMarkdown.includes("lumiere:v1"));
	assert.ok(!parsed.naturalMarkdown.includes("cd21bcf3"));
	assert.ok(!parsed.naturalMarkdown.includes("awaiting your reply"));
	assert.ok(parsed.naturalMarkdown.includes("**src/ui/mod.rs:342-345**"));
	assert.ok(parsed.naturalMarkdown.includes("````rust\n/// ```rust\n"));
	assert.ok(parsed.naturalMarkdown.includes("/// // you: keep literal inside code"));
	assert.ok(parsed.naturalMarkdown.includes("\nCan we simplify this?\n"));
	assert.ok(parsed.naturalMarkdown.includes("**src/old.ts:12 (old)** *(outdated)*"));
	assert.ok(parsed.naturalMarkdown.endsWith("Why was this removed?"));

	const toolPrompt = buildToolPromptContent(parsed);
	assert.ok(toolPrompt.includes("`lumiere_reply`"));
	assert.ok(toolPrompt.includes("'/home/ubuntu/code/lumiere'"));
	assert.ok(toolPrompt.includes('Reply ONLY via that tool (whether you agree and what you would change). Do not answer or summarize in chat; at most write "Replied."'));
	assert.ok(toolPrompt.includes("\nEarlier comments of a thread: lumiere thread show <thread-id> --repo '/home/ubuntu/code/lumiere'\n\n"));
	assert.ok(!toolPrompt.includes("lumiere:v1"));
	assert.ok(toolPrompt.includes("## Thread cd21bcf3"));
});

test("formatNaturalReviewMarkdown handles multi-repo workspaces and file-level threads", () => {
	const workspace = [
		"# Repository: api (/work/api)",
		"",
		"## Thread a1b2c3d4 · Cargo.toml · awaiting your reply",
		"",
		"you: Bump MSRV here too.",
		"",
		"# Repository: web (/work/web)",
		"",
		"## Thread e5f60718 · src/app.ts line 4 (RIGHT)",
		"",
		"you: Rename this prop.",
	].join("\n");

	const { naturalMarkdown, threads } = formatNaturalReviewMarkdown(workspace);
	assert.deepEqual(threads, [
		{ id: "a1b2c3d4", filename: "Cargo.toml", location: "Cargo.toml" },
		{ id: "e5f60718", filename: "src/app.ts", location: "src/app.ts:4" },
	]);
	assert.equal(
		naturalMarkdown,
		"### api\n\n**Cargo.toml**\n\nBump MSRV here too.\n\n### web\n\n**src/app.ts:4**\n\nRename this prop.",
	);
});

test("extension intercepts input, executes lumiere_reply --json, caches renders, and switches display modes", async () => {
	const handlers = new Map<string, Array<(...args: any[]) => any>>();
	let registeredTool: ToolDefinition | undefined;
	let messageRenderer: MessageRenderer<any> | undefined;
	const sentMessages: Array<{ message: any; options: any }> = [];
	const appendedEntries: Array<{ customType: string; data: any }> = [];
	const execCalls: Array<{ bin: string; args: string[]; options: any }> = [];
	let activeTools = [LUMIERE_REPLY_TOOL_NAME, "bash"];
	let nextExecResult = {
		code: 0,
		stdout: JSON.stringify({
			id: "cd21bcf3",
			repository: "lumiere",
			repository_path: "/home/ubuntu/code/lumiere",
			review_target: "branch:main",
			file: "src/ui/mod.rs",
			side: "new",
			start_line: 342,
			end_line: 345,
			comment: { id: "c1", author: "agent", author_name: "pi", body: "ok", created_at: 1 },
		}),
		stderr: "",
		killed: false,
	};

	const fakePi = {
		on(event: string, handler: (...args: any[]) => any) {
			const list = handlers.get(event) ?? [];
			list.push(handler);
			handlers.set(event, list);
			return () => {};
		},
		registerTool(tool: ToolDefinition) {
			registeredTool = tool;
		},
		registerMessageRenderer(customType: string, renderer: MessageRenderer<any>) {
			assert.equal(customType, LUMIERE_REVIEW_MESSAGE_TYPE);
			messageRenderer = renderer;
		},
		sendMessage(message: any, options: any) {
			sentMessages.push({ message, options });
		},
		appendEntry(customType: string, data: any) {
			appendedEntries.push({ customType, data });
		},
		getActiveTools() {
			return activeTools;
		},
		async exec(bin: string, args: string[], options?: any) {
			execCalls.push({ bin, args, options });
			return nextExecResult;
		},
	} as unknown as ExtensionAPI;

	const notifications: Array<{ msg: string; type?: string | undefined }> = [];
	const branchEntries: any[] = [];
	const fakeCtx = {
		cwd: "/home/ubuntu/code/lumiere",
		ui: {
			notify(msg: string, type?: string) {
				notifications.push({ msg, type });
			},
		},
		sessionManager: {
			getBranch() {
				return branchEntries;
			},
		},
	} as unknown as ExtensionContext;

	const controller = registerLumiereReviewDisplay(fakePi, "/custom/lumiere");
	assert.equal(controller.getMode(), "natural");
	assert.ok(registeredTool);
	assert.ok(messageRenderer);

	const inputHandler = handlers.get("input")?.[0];
	assert.ok(inputHandler);

	// Normal prompt passes through untouched.
	assert.deepEqual(inputHandler({ type: "input", text: "hello", source: "interactive" }, fakeCtx), {
		action: "continue",
	});
	assert.equal(sentMessages.length, 0);

	// Lumiere prompt is intercepted and rewritten for lumiere_reply when active.
	assert.deepEqual(
		inputHandler({ type: "input", text: SAMPLE_LIVE_PROMPT, source: "interactive", streamingBehavior: "followUp" }, fakeCtx),
		{ action: "handled" },
	);
	assert.equal(sentMessages.length, 1);
	const firstSent = sentMessages[0]!;
	assert.equal(firstSent.message.customType, LUMIERE_REVIEW_MESSAGE_TYPE);
	assert.equal(firstSent.options.triggerTurn, true);
	assert.equal(firstSent.options.deliverAs, "followUp");
	assert.ok(firstSent.message.content.includes("`lumiere_reply`"));
	assert.ok(!firstSent.message.content.includes("lumiere:v1"));

	// When lumiere_reply is inactive, original bash prompt is preserved without the HTML trailer.
	activeTools = ["bash"];
	assert.deepEqual(inputHandler({ type: "input", text: SAMPLE_LIVE_PROMPT, source: "interactive" }, fakeCtx), {
		action: "handled",
	});
	assert.equal(sentMessages[1]!.message.content, SAMPLE_LIVE_PROMPT_BODY);
	inputHandler({ type: "input", text: `my draft <hc from="t19">${SAMPLE_LIVE_PROMPT}</hc>`, source: "interactive" }, fakeCtx);
	const draftedSent = sentMessages.pop()!;
	assert.equal(draftedSent.message.content, `my draft <hc from="t19">${SAMPLE_LIVE_PROMPT_BODY}</hc>`);
	activeTools = [LUMIERE_REPLY_TOOL_NAME, "bash"];

	// Execute lumiere_reply with a Markdown body starting with `-` (must use `--body=...` and `--json`).
	const replyBody = "- Agreed, I can simplify that.\n- Will wait for your go-ahead.";
	const toolResult = await registeredTool!.execute(
		"call-1",
		{ thread_id: "cd21bcf3", body: replyBody, repo: "/home/ubuntu/code/lumiere" },
		undefined,
		undefined,
		fakeCtx as any,
	);
	assert.equal(execCalls.length, 1);
	const firstExec = execCalls[0]!;
	assert.equal(firstExec.bin, "/custom/lumiere");
	assert.deepEqual(firstExec.args, [
		"thread",
		"reply",
		"cd21bcf3",
		"--repo=/home/ubuntu/code/lumiere",
		"--author",
		"pi",
		`--body=${replyBody}`,
		"--json",
	]);
	assert.equal((toolResult.details as any).location, "src/ui/mod.rs:342-345");
	assert.equal((toolResult.content[0] as any).text, "Replied to thread cd21bcf3 on src/ui/mod.rs:342-345.");

	// Verify old-side single-line and file-level JSON locations.
	nextExecResult = {
		code: 0,
		stdout: JSON.stringify({
			id: "deadbeef",
			file: "src/old.ts",
			side: "old",
			start_line: 12,
			end_line: 12,
		}),
		stderr: "",
		killed: false,
	};
	const oldResult = await registeredTool!.execute(
		"call-old",
		{ thread_id: "deadbeef", body: "Removed in cleanup." },
		undefined,
		undefined,
		fakeCtx as any,
	);
	assert.equal((oldResult.details as any).location, "src/old.ts:12 (old)");

	nextExecResult = {
		code: 0,
		stdout: JSON.stringify({
			id: "file1234",
			file: "Cargo.toml",
			side: null,
			start_line: null,
			end_line: null,
		}),
		stderr: "",
		killed: false,
	};
	const fileResult = await registeredTool!.execute(
		"call-file",
		{ thread_id: "file1234", body: "Bumped." },
		undefined,
		undefined,
		fakeCtx as any,
	);
	assert.equal((fileResult.details as any).location, "Cargo.toml");

	// Escaped ANSI/control characters in JSON file paths are stripped before caching and display.
	nextExecResult = {
		code: 0,
		stdout: JSON.stringify({
			id: "ctrl1234",
			file: "src/\x1b[31mevil\r\n.rs",
			side: "new",
			start_line: 7,
			end_line: 7,
		}),
		stderr: "",
		killed: false,
	};
	const ctrlResult = await registeredTool!.execute(
		"call-ctrl",
		{ thread_id: "ctrl1234", body: "Checked." },
		undefined,
		undefined,
		fakeCtx as any,
	);
	assert.equal((ctrlResult.details as any).location, "src/evil.rs:7");
	assert.equal((ctrlResult.content[0] as any).text, "Replied to thread ctrl1234 on src/evil.rs:7.");

	// Non-JSON stdout on exit 0 throws an explicit schema/parse error.
	nextExecResult = { code: 0, stdout: "Replied to thread x on a.rs.\n", stderr: "", killed: false };
	await assert.rejects(
		() => registeredTool!.execute("call-bad-json", { thread_id: "x", body: "hi" }, undefined, undefined, fakeCtx as any),
		/Invalid JSON response/,
	);

	// Non-zero exit strips Lumiere's ANSI SGR escapes, `\r`, and `error:` prefix before throwing.
	nextExecResult = {
		code: 1,
		stdout: "",
		stderr: "\x1b[91m\rerror:\x1b[0m thread missing is resolved\n",
		killed: false,
	};
	await assert.rejects(
		() => registeredTool!.execute("call-err", { thread_id: "missing", body: "hi" }, undefined, undefined, fakeCtx as any),
		(error: unknown) => {
			assert.ok(error instanceof Error);
			assert.equal(error.message, "thread missing is resolved");
			return true;
		},
	);

	// Render custom review message across modes & check O(1) cache reference identity.
	const theme = createFakeTheme();
	const reviewComponent = messageRenderer!(
		firstSent.message,
		{ expanded: false, outputPad: 1, keyText: () => "", keyHint: () => "" },
		theme,
	)!;

	const naturalLines1 = reviewComponent.render(80);
	const naturalLines2 = reviewComponent.render(80);
	assert.equal(naturalLines1, naturalLines2, "repeated renders at same width/mode must return cached array identity");
	assert.ok(naturalLines1.join("\n").includes("Can we simplify this?"));
	assert.ok(!naturalLines1.join("\n").includes("Answer each thread below"));
	assert.ok(!naturalLines1.join("\n").includes("Earlier comments of a thread"));

	const resizedLines = reviewComponent.render(60);
	assert.notEqual(resizedLines, naturalLines1);
	assert.equal(reviewComponent.render(60), resizedLines);

	// Render lumiere_reply tool call & result across natural / raw / off.
	let toolInvalidations = 0;
	const makeToolContext = (overrides: Partial<ToolRenderContext> = {}): ToolRenderContext =>
		({
			args: { thread_id: "cd21bcf3", body: replyBody, repo: "/home/ubuntu/code/lumiere" },
			toolCallId: "call-1",
			invalidate: () => {
				toolInvalidations += 1;
			},
			lastComponent: undefined,
			state: {},
			cwd: "/home/ubuntu/code/lumiere",
			executionStarted: true,
			argsComplete: true,
			isPartial: false,
			expanded: false,
			showImages: true,
			isError: false,
			durationMs: 42,
			outputPad: 1,
			keyText: () => "",
			keyHint: () => "",
			...overrides,
		}) as ToolRenderContext;

	const callComponent = registeredTool!.renderCall!(
		{ thread_id: "cd21bcf3", body: replyBody, repo: "/home/ubuntu/code/lumiere" },
		theme,
		makeToolContext(),
	);
	const resultComponent = registeredTool!.renderResult!(
		toolResult,
		{ expanded: false, isPartial: false },
		theme,
		makeToolContext(),
	);

	const callNatural1 = callComponent.render(80);
	assert.equal(callComponent.render(80), callNatural1);
	assert.ok(callNatural1.join("\n").includes("src/ui/mod.rs:342-345"));
	assert.ok(callNatural1.join("\n").includes("Agreed, I can simplify that."));
	assert.deepEqual(resultComponent.render(80), []);

	// Switch to `off`: review and successful reply collapse to [], errors remain visible.
	controller.setMode("off", fakeCtx);
	assert.equal(toolInvalidations, 1);
	assert.deepEqual(appendedEntries.at(-1), { customType: LUMIERE_DISPLAY_ENTRY_TYPE, data: { mode: "off" } });
	assert.deepEqual(reviewComponent.render(80), []);
	assert.deepEqual(callComponent.render(80), []);
	assert.deepEqual(resultComponent.render(80), []);
	// A typed draft stays visible in `off`; the review it preceded does not.
	const draftedLines = messageRenderer!(
		draftedSent.message,
		{ expanded: false, outputPad: 1, keyText: () => "", keyHint: () => "" },
		theme,
	)!
		.render(80)
		.join("\n");
	assert.ok(draftedLines.includes("my draft"));
	assert.ok(!draftedLines.includes("src/ui/mod.rs"));

	const errResultComponent = registeredTool!.renderResult!(
		{ content: [{ type: "text", text: "thread is resolved" }], details: undefined as any },
		{ expanded: false, isPartial: false },
		theme,
		makeToolContext({ toolCallId: "call-err", isError: true }),
	);
	assert.ok(errResultComponent.render(80).join("\n").includes("thread is resolved"));

	// Switch to `raw`: shows full prompt and tool metadata.
	controller.setMode("raw", fakeCtx);
	assert.ok(reviewComponent.render(80).join("\n").includes("[lumiere]"));
	assert.ok(reviewComponent.render(80).join("\n").includes("lumiere_reply"));
	assert.ok(callComponent.render(80).join("\n").includes("lumiere_reply cd21bcf3"));
	assert.ok(resultComponent.render(80).join("\n").includes("Replied to thread cd21bcf3 on src/ui/mod.rs:342-345."));

	// Session restore loads persisted mode and thread locations from review and toolResult entries.
	branchEntries.push(
		{
			type: "custom",
			customType: LUMIERE_DISPLAY_ENTRY_TYPE,
			data: { mode: "off" },
		},
		{
			type: "custom_message",
			customType: LUMIERE_REVIEW_MESSAGE_TYPE,
			details: {
				threads: [{ id: "restored1", filename: "src/lib.rs", location: "src/lib.rs:9" }],
			},
		},
		{
			type: "message",
			message: {
				role: "toolResult",
				toolName: LUMIERE_REPLY_TOOL_NAME,
				details: { threadId: "restored2", location: "src/main.rs:3" },
			},
		},
	);
	const sessionStart = handlers.get("session_start")?.[0];
	assert.ok(sessionStart);
	sessionStart({ type: "session_start", reason: "resume" }, fakeCtx);
	assert.equal(controller.getMode(), "off");

	// Cycling from `off` returns to `natural`, where restored thread locations render on first frame.
	assert.equal(controller.cycleMode(fakeCtx), "natural");
	assert.ok(notifications.some((n) => n.msg === "Lumiere display: natural"));

	const restoredCall = registeredTool!.renderCall!(
		{ thread_id: "restored2", body: "Done." },
		theme,
		makeToolContext({ toolCallId: "call-restored" }),
	);
	assert.ok(restoredCall.render(80).join("\n").includes("src/main.rs:3"));

	// Read-only PiTools prompts (with versioned trailer) are intercepted, preserve tool-only
	// instructions verbatim, format naturally, and hide completely when display is `off`.
	const roPrompt = [
		'Lumiere review comments. Answer each thread below by calling the `lumiere_reply` tool with `thread_id`, `repo` ("/home/ubuntu/code/lumiere"), and `body` (your Markdown reply).',
		'Reply ONLY via that tool (whether you agree and what you would change). Do not answer or summarize in chat; at most write "Replied." Edit code only after I approve in that thread.',
		'Earlier comments of a thread: call `lumiere_thread_show` with `thread_id` and `repo` ("/home/ubuntu/code/lumiere").',
		"",
		"## Thread ro123456 · src/lib.rs line 7 (RIGHT)",
		"",
		"you: Check this invariant.",
		"",
		'<!-- lumiere:v1 {"repo":"/home/ubuntu/code/lumiere"} -->',
	].join("\n");
	const sentBeforeRo = sentMessages.length;
	assert.deepEqual(inputHandler({ type: "input", text: roPrompt, source: "rpc" }, fakeCtx), {
		action: "handled",
	});
	assert.equal(sentMessages.length, sentBeforeRo + 1);
	const roSent = sentMessages.at(-1)!;
	assert.equal(roSent.message.customType, LUMIERE_REVIEW_MESSAGE_TYPE);
	assert.ok(roSent.message.content.includes("`lumiere_reply` tool"));
	assert.ok(roSent.message.content.includes("`lumiere_thread_show`"));
	assert.ok(!roSent.message.content.includes("<!-- lumiere:v1 "));
	assert.equal(roSent.message.details.naturalMarkdown, "**src/lib.rs:7**\n\nCheck this invariant.");

	const roComponent = messageRenderer!(
		roSent.message,
		{ expanded: false, outputPad: 1, keyText: () => "", keyHint: () => "" },
		theme,
	)!;
	assert.ok(roComponent.render(80).join("\n").includes("Check this invariant."));
	controller.setMode("off", fakeCtx);
	assert.deepEqual(roComponent.render(80), []);
});
