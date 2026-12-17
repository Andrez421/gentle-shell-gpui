// Gentle Shell GPUI: the `screen` tool. Agents launch desktop apps, look at
// their windows and use them, through `gentle-screen` (the app's command);
// a screenshot comes back as an image the conversation shows. Input only
// reaches apps this tool launched. Written by the app; edits here are
// overwritten.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { StringEnum } from "@earendil-works/pi-ai";
import { Type } from "typebox";
import { execFile } from "node:child_process";
import { promises as fs } from "node:fs";

// The app's executable, filled in when the app writes this file.
const APP = __GENTLE_APP__;

// __HOST_PATH__

const OPS = ["launch", "windows", "screenshot", "click", "type", "key", "scroll", "quit"];

type Json = Record<string, unknown>;

/** Runs one operation; its `{ok}` or `{error}` answer. */
async function run(op: Json, signal?: AbortSignal): Promise<Json> {
	const app = await hostPath(APP, signal);
	const { promise, resolve, reject } = Promise.withResolvers<Json>();
	execFile(app, ["--screen", "--json", JSON.stringify(op)], { signal, maxBuffer: 8 << 20 }, (error, stdout, stderr) => {
		const text = stdout.trim();
		if (text) {
			try {
				return resolve(JSON.parse(text) as Json);
			} catch {}
		}
		reject(launchError(app, error, stderr, "gentle-screen"));
	});
	return promise;
}

export default function gentleScreen(pi: ExtensionAPI) {
	pi.registerTool({
		name: "screen",
		label: "Screen",
		description:
			"Launch a desktop app, look at its windows and use it, to check what you built. " +
			"launch {command: [program, ...args], app?, cwd?, wait?} starts it and answers its first window (app names the app when the command hands off, e.g. ['open', '-a', 'Calculator'] with app 'Calculator'). " +
			"windows {app?, pid?} lists windows (frontmost first). screenshot {window | app | pid} shows you a window (or the whole screen with none). " +
			"click {window, x, y, button?, count?}, type {window, text, per_key?}, key {window, keys: 'enter', 'cmd+s', 'ctrl+shift+tab'}, scroll {window, dy, x?, y?}: x and y are pixels of that window's screenshot. " +
			"Pass screenshot: true on click, type, key or scroll to get the window's screenshot after the input in the same answer: use it instead of a separate screenshot call. " +
			"type sends text in chunks; per_key: true sends one key event per character, for an app that only takes the first character of what you type. " +
			"quit {pid} stops an app you launched. Input only reaches apps launched with this tool, never the user's own. " +
			"On macOS input reaches the app in the background when it can (a control pressed or a text field focused through Accessibility, keys without cmd sent to the app, a scroll bar moved): the user's pointer and front app stay. Otherwise (cmd shortcuts, right or double clicks, a canvas or editor, no scroll bar) it brings the app to the front and moves the pointer. " +
			"Windows and Linux (X11/XWayland) send events directly to the window without moving the pointer or requesting focus. Apps may ignore events. Never retry in the foreground without the user's explicit permission. " +
			"Each input answer says which: mode 'background' or 'foreground'. foreground: true always takes the front path. If the launched app can't be brought to the front, foreground input fails. Check each step with a screenshot (screenshot: true on the input itself).",
		parameters: Type.Object({
			op: StringEnum(OPS, { description: "What to do" }),
			command: Type.Optional(Type.Array(Type.String(), { description: "launch: the program and its arguments" })),
			app: Type.Optional(Type.String({ description: "An app's name (part of it)" })),
			cwd: Type.Optional(Type.String()),
			wait: Type.Optional(Type.Number({ description: "launch: seconds to wait for a window (20)" })),
			pid: Type.Optional(Type.Number()),
			window: Type.Optional(Type.Number({ description: "A window id from windows or launch" })),
			x: Type.Optional(Type.Number()),
			y: Type.Optional(Type.Number()),
			button: Type.Optional(StringEnum(["left", "right", "middle"])),
			count: Type.Optional(Type.Number({ description: "click: 2 for a double click" })),
			text: Type.Optional(Type.String()),
			keys: Type.Optional(Type.String()),
			dy: Type.Optional(Type.Number({ description: "scroll: pixels, positive is down" })),
			foreground: Type.Optional(
				Type.Boolean({ description: "click, type, key, scroll: bring the app to the front (moves the pointer) instead of trying the background first" }),
			),
			screenshot: Type.Optional(
				Type.Boolean({ description: "click, type, key, scroll: also answer the window's screenshot after the input" }),
			),
			per_key: Type.Optional(Type.Boolean({ description: "type: one key event per character (slower)" })),
		}),
		async execute(_id, p, signal) {
			const answer = await run({ ...p }, signal);
			if (answer.error) throw new Error(JSON.stringify(answer.error));
			const ok = (answer.ok ?? {}) as Json;
			// A screenshot, or an input's (`screenshot: true`) beside `done`.
			const shot = (p.op === "screenshot" ? ok : ok.screenshot) as Json | undefined;
			if (shot && typeof shot.path === "string") {
				let data: string;
				let path: string | undefined;
				try {
					// Finish translating even after cancellation so finally can remove the file.
					path = await hostPath(shot.path);
					signal?.throwIfAborted();
					data = (await fs.readFile(path)).toString("base64");
				} catch (error) {
					if (p.op === "screenshot") throw error;
					// The input already happened: say so, never as a failure to retry.
					const answer = { done: true, mode: ok.mode, screenshot_error: `the screenshot could not be read: ${(error as Error).message}` };
					return { content: [{ type: "text", text: JSON.stringify(answer, null, 1) }], details: undefined };
				} finally {
					if (path) await fs.rm(path, { force: true }).catch(() => {});
				}
				const what = shot.window ? `window ${shot.window}` : "the screen";
				const done = p.op === "screenshot" ? "" : `${p.op} done (mode ${ok.mode}). `;
				return {
					content: [
						{ type: "text", text: `${done}Screenshot of ${what} (${shot.width}×${shot.height}; click in these pixels)` },
						{ type: "image", data, mimeType: typeof shot.mime === "string" ? shot.mime : "image/png" },
					],
					details: undefined,
				};
			}
			return { content: [{ type: "text", text: JSON.stringify(ok, null, 1) }], details: undefined };
		},
	});
}
