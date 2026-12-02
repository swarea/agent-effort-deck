/**
 * Agent Effort Deck's extension for Pi.
 *
 * AED writes this file to a private directory for one launch and starts
 * `pi --mode rpc -ne -e <file>`, so it is the only extension loaded. It talks
 * to AED only through Pi's RPC extension UI subprotocol on the same stdio pipe:
 *
 * - `ctx.ui.setStatus("aed", JSON)` reports, once per session start, that the
 *   extension is loaded, with Pi's version and the active tools.
 * - `ctx.ui.input("aed:<tool>", JSON)` asks AED to answer an AED tool call.
 *   AED replies with the value `{"ok": boolean, "text": string}`.
 * - `ctx.ui.confirm("aed:approve", JSON)` asks the operator to approve a tool
 *   call. A decline, a cancellation, an abort or an error blocks the call.
 *
 * AED fills in the two descriptions below when it writes the file.
 */
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { VERSION } from "@earendil-works/pi-coding-agent";
import { realpathSync } from "node:fs";
import { isAbsolute, relative, resolve } from "node:path";
import { Type } from "typebox";

const PROTOCOL = 2;
const STATUS_DESCRIPTION: string = __AED_STATUS_DESCRIPTION__;
const REQUEST_DESCRIPTION: string = __AED_REQUEST_DESCRIPTION__;
/** AED's instructions, appended to the system prompt of every run. Pi's own
 * --append-system-prompt flag is left free, so the user's APPEND_SYSTEM.md
 * still loads. */
const INSTRUCTIONS: string = __AED_INSTRUCTIONS__;
const AED_TOOLS = new Set(["aed_status", "aed_request_resources"]);
/** Pi's built-in tools that only read, exempt from approval for paths in the
 * working directory. Every other tool call needs the operator, including
 * grep and find, which can download a search tool when it is missing. */
const READ_ONLY = new Set(["read", "ls"]);

/** Whether a read stays in the working directory, following symbolic links.
 * A path that cannot be resolved, such as a missing file or a dangling link,
 * is not known to stay inside, so it needs the operator. */
function inWorkingDirectory(input: unknown, cwd: string): boolean {
	const raw = (input as { path?: unknown } | undefined)?.path;
	const target = typeof raw === "string" ? raw.replace(/^@/, "") : ".";
	if (target.startsWith("~")) return false;
	try {
		const root = realpathSync(cwd);
		const inside = relative(root, realpathSync(resolve(cwd, target)));
		return inside === "" || (!inside.startsWith("..") && !isAbsolute(inside));
	} catch {
		return false;
	}
}

type Answer = { ok: boolean; text: string };

async function ask(
	ctx: ExtensionContext,
	tool: string,
	payload: Record<string, unknown>,
	signal?: AbortSignal,
): Promise<Answer> {
	const raw = await ctx.ui.input(`aed:${tool}`, JSON.stringify({ protocol: PROTOCOL, ...payload }), {
		signal,
		timeout: 30_000,
	});
	if (raw === undefined) return { ok: false, text: "AED did not answer." };
	try {
		const parsed = JSON.parse(raw) as { ok?: unknown; text?: unknown };
		if (typeof parsed.text === "string") return { ok: parsed.ok === true, text: parsed.text };
	} catch {
		// Reported below.
	}
	return { ok: false, text: "AED returned an unreadable answer." };
}

function toolResult(answer: Answer) {
	return {
		content: [{ type: "text" as const, text: answer.text }],
		details: undefined,
		...(answer.ok ? {} : { isError: true }),
	};
}

export default function aed(pi: ExtensionAPI) {
	pi.registerTool({
		name: "aed_status",
		label: "AED status",
		description: STATUS_DESCRIPTION,
		promptSnippet: "Read the operator's Agent Effort Deck",
		parameters: Type.Object({}),
		executionMode: "sequential",
		async execute(toolCallId, _params, signal, _onUpdate, ctx) {
			return toolResult(await ask(ctx, "aed_status", { toolCallId }, signal));
		},
	});

	pi.registerTool({
		name: "aed_request_resources",
		label: "AED request",
		description: REQUEST_DESCRIPTION,
		promptSnippet: "Ask the AED operator for resources",
		parameters: Type.Object({
			capability: Type.String({ description: "The capability requested." }),
			reason: Type.String({ description: "Briefly explain the task or decision that needs it." }),
			urgent: Type.Optional(Type.Boolean()),
		}),
		executionMode: "sequential",
		async execute(toolCallId, params, signal, _onUpdate, ctx) {
			return toolResult(await ask(ctx, "aed_request_resources", { toolCallId, arguments: params }, signal));
		},
	});

	pi.on("tool_call", async (event, ctx) => {
		if (AED_TOOLS.has(event.toolName)) return undefined;
		if (READ_ONLY.has(event.toolName) && inWorkingDirectory(event.input, ctx.cwd)) return undefined;
		const approved = await ctx.ui.confirm(
			"aed:approve",
			JSON.stringify({
				protocol: PROTOCOL,
				toolCallId: event.toolCallId,
				toolName: event.toolName,
				input: event.input,
			}),
			{ signal: ctx.signal },
		);
		if (approved === true) return undefined;
		return { block: true, reason: "Declined by the AED operator." };
	});

	// Each model request waits for AED: Pi takes the model and the thinking
	// level in separate commands and reads both when a request starts, so a
	// request between the two would run on half a change. AED answers at
	// once unless a change is in flight, and closes the session if Pi does
	// not confirm a change within 15 seconds. The hold outlasts that, so an
	// unconfirmed change ends the session before a request can go out on
	// it. Only an AED that stopped answering lets a request go after this.
	pi.on("turn_start", async (_event, ctx) => {
		await ctx.ui.input("aed:turn", JSON.stringify({ protocol: PROTOCOL }), {
			signal: ctx.signal,
			timeout: 45_000,
		});
	});

	pi.on("before_agent_start", async (event) => ({
		systemPrompt: `${event.systemPrompt}\n\n${INSTRUCTIONS}`,
	}));

	pi.on("session_start", (_event, ctx) => {
		ctx.ui.setStatus(
			"aed",
			JSON.stringify({
				protocol: PROTOCOL,
				event: "ready",
				version: VERSION,
				sessionId: ctx.sessionManager.getSessionId(),
				tools: pi.getActiveTools(),
			}),
		);
	});
}
