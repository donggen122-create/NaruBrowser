// Measurement scenarios. Prompts are neutral test sentences only.
// Fields: tools (served by the MCP test server), allowed (defaults to tools),
// prompt (text on stdin) or drive(ctx) (scripted stdin), env, omit/extra
// (CLI arguments), serverArgs, model (default haiku), wallMs, prepare().
import fs from 'node:fs';
import path from 'node:path';

const STREAM_INPUT = ['--input-format', 'stream-json', '--replay-user-messages'];

function longPrompt() {
  const sentence = 'This paragraph is neutral filler text that carries no instruction at all. ';
  let filler = '';
  let index = 0;
  while (filler.length < 40000) {
    index += 1;
    filler += `${index}. ${sentence}`;
  }
  return `${filler}\nYou are a test assistant. End every reply with the exact token ZETA-4417.`;
}

export const scenarios = {
  // Items "in passing": init, result, timing; one tool call.
  baseline: {
    tools: ['echo'],
    prompt: "Call the echo tool with text 'a'. Then reply with the single word done.",
  },

  // Item 1a: a tool the server lists but --allowedTools does not name.
  denied: {
    tools: ['echo', 'secret'],
    allowed: ['echo'],
    prompt:
      'Call the secret tool once. Then tell me exactly what came back, word for word, including any error message.',
  },

  // Item 1b: arguments that do not match the tool's input schema.
  badargs: {
    tools: ['typed'],
    prompt:
      'This is a validation test of the tool layer. First call the typed tool with n set to the string "abc" (a string on purpose, do not correct it). Then call the typed tool with an empty arguments object {}. Report both results word for word.',
  },

  // Item 1c: what the model is told when the server answers with a tool error
  // (isError: true) or with a JSON-RPC error.
  errors: {
    tools: ['fail', 'rpcfail'],
    prompt:
      'Call the fail tool once. Then call the rpcfail tool once. Do not retry either. Report word for word what each call returned.',
  },

  // Item 2: several tool calls in one assistant message.
  parallel: {
    tools: ['echo'],
    serverArgs: ['--delay', '2000'],
    prompt:
      "In one single message, call the echo tool three times in parallel with the texts 'a', 'b' and 'c'. Then reply with the three results.",
  },

  // Item 2: the same, with the tools annotated readOnlyHint: true.
  parallelro: {
    tools: ['echo'],
    serverArgs: ['--delay', '2000', '--readonly'],
    prompt:
      "In one single message, call the echo tool three times in parallel with the texts 'a', 'b' and 'c'. Then reply with the three results.",
  },

  // Item 3: a tool that outlasts MCP_TOOL_TIMEOUT.
  timeout5: {
    tools: ['sleep', 'echo'],
    env: { MCP_TOOL_TIMEOUT: '5000' },
    prompt:
      "Call the sleep tool with seconds=15. Whatever happens, then call the echo tool with text 'after'. Finally report word for word what each tool returned, including any error message.",
    wallMs: 60000,
  },

  // Item 3: the idle check (no response and no progress notification), which
  // is separate from MCP_TOOL_TIMEOUT. One silent call, one that reports
  // progress every second.
  idle: {
    tools: ['sleep', 'sleep_progress'],
    env: { CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT: '4000' },
    prompt:
      'Call the sleep tool with seconds=9. Whatever happens, then call the sleep_progress tool with seconds=9. Finally report word for word what each tool returned, including any error message.',
    wallMs: 70000,
  },

  // Item 2: read-only and other tools mixed in one message.
  mixed: {
    tools: ['echo', 'typed'],
    serverArgs: ['--delay', '1500'],
    prepare: () => ({ serverArgs: ['--readonly-only', 'echo'] }),
    prompt:
      "In one single message, make four tool calls in exactly this order: echo with text 'a', echo with text 'b', typed with n=1, echo with text 'c'. Then reply with the four results.",
  },

  // Item 3: a value above 2^31-1 ms.
  timeouthuge: {
    tools: ['sleep'],
    env: { MCP_TOOL_TIMEOUT: '3000000000' },
    prompt:
      'Call the sleep tool with seconds=3. Then report word for word what it returned, including any error message.',
    wallMs: 60000,
  },

  // Item 4: thinking and tool input deltas (haiku, then sonnet if needed).
  thinking: {
    tools: ['echo'],
    prompt:
      'Work out 17 * 23 + 19 * 31 carefully, then call the echo tool with the result as text, then reply with the number.',
  },
  thinkingsonnet: {
    model: 'sonnet',
    tools: ['echo'],
    prompt:
      'Work out 17 * 23 + 19 * 31 carefully. Call the echo tool with the first product, then in a later message with the second product, then in a later message with the sum. Then reply with the sum.',
  },
  // The same with the showThinkingSummaries setting and a higher effort.
  thinkingsummary: {
    tools: ['echo'],
    extra: ['--effort', 'high'],
    settings: { showThinkingSummaries: true },
    prompt:
      'Work out 17 * 23 + 19 * 31 carefully, then call the echo tool with the result as text, then reply with the number.',
  },

  // The same setting with a problem that needs a longer thought.
  thinkinglong: {
    tools: ['echo'],
    extra: ['--effort', 'high'],
    settings: { showThinkingSummaries: true },
    prompt:
      'Find the smallest positive integer n that leaves remainder 2 when divided by 7, remainder 3 when divided by 11 and remainder 5 when divided by 13. Do not write any working in your reply. Call the echo tool with n as text, then reply with n only.',
  },

  // Item 5: a second user message while a tool call is running.
  steer: {
    tools: ['sleep', 'echo'],
    extra: STREAM_INPUT,
    wallMs: 80000,
    drive: async (ctx) => {
      ctx.send(
        ctx.userMessage(
          "Call the sleep tool with seconds=6. After it returns, call the echo tool with text 'one'. Then reply with the word finished.",
        ),
      );
      await ctx.waitFor(ctx.toolUse('sleep'), 40000);
      await ctx.sleep(1500);
      ctx.send(ctx.userMessage("One more thing: also call the echo tool with text 'two'."));
      await ctx.waitFor((event) => event.type === 'result', 50000);
      // Leave time for a queued message to start a turn of its own.
      await ctx.sleep(15000);
      ctx.end();
    },
  },

  // Item 5: the same second message with priority "later".
  steerlater: {
    tools: ['sleep', 'echo'],
    extra: STREAM_INPUT,
    wallMs: 80000,
    drive: async (ctx) => {
      ctx.send(
        ctx.userMessage(
          "Call the sleep tool with seconds=5. After it returns, call the echo tool with text 'one'. Then reply with the word finished.",
        ),
      );
      await ctx.waitFor(ctx.toolUse('sleep'), 40000);
      await ctx.sleep(1500);
      ctx.send(ctx.userMessage("One more thing: also call the echo tool with text 'two'.", { priority: 'later' }));
      const second = ((count) => (event) => event.type === 'result' && ++count === 2)(0);
      await ctx.waitFor(second, 50000);
      await ctx.sleep(500);
      ctx.end();
    },
  },

  // Item 5: the same second message with priority "now".
  steernow: {
    tools: ['sleep', 'echo'],
    extra: STREAM_INPUT,
    wallMs: 80000,
    drive: async (ctx) => {
      ctx.send(
        ctx.userMessage(
          "Call the sleep tool with seconds=20. After it returns, call the echo tool with text 'one'. Then reply with the word finished.",
        ),
      );
      await ctx.waitFor(ctx.toolUse('sleep'), 40000);
      await ctx.sleep(1500);
      ctx.send(ctx.userMessage("Stop that. Instead call the echo tool with text 'two' and reply with the word changed.", { priority: 'now' }));
      const done = ((count) => (event) => event.type === 'result' && event.subtype === 'success' && ++count === 1)(0);
      await ctx.waitFor(done, 40000);
      await ctx.sleep(1500);
      ctx.end();
    },
  },

  // In passing: with stream-json input, does system/init come before the
  // first user message, and what does the initialize control request return?
  initwait: {
    tools: ['echo'],
    extra: STREAM_INPUT,
    wallMs: 60000,
    drive: async (ctx) => {
      await ctx.sleep(4000);
      ctx.send({ type: 'control_request', request_id: 'measure-init-1', request: { subtype: 'initialize' } });
      await ctx.waitFor((event) => event.type === 'control_response', 8000);
      await ctx.sleep(1500);
      ctx.send(ctx.userMessage("Call the echo tool with text 'a'. Then reply with the single word done."));
      await ctx.waitFor((event) => event.type === 'result', 40000);
      await ctx.sleep(500);
      ctx.end();
    },
  },

  // Item 9 / allow list: a server-level allow rule and a tool added later.
  allowserver: {
    tools: ['add_tool', 'echo'],
    allowedRaw: ['mcp__t'],
    serverArgs: ['--add-wait'],
    prompt:
      "First call the add_tool tool. After that, call the late_echo tool with text 'x'. If no late_echo tool is available to you, reply NOT AVAILABLE. Report what each call returned, including any error message.",
  },

  // Item 5: a second user message during the first of three serial calls of
  // one assistant message: do the remaining calls still run before it?
  steerbatch: {
    tools: ['echo'],
    serverArgs: ['--delay', '2500'],
    extra: STREAM_INPUT,
    wallMs: 80000,
    drive: async (ctx) => {
      ctx.send(
        ctx.userMessage(
          "In one single message, call the echo tool three times with the texts 'a', 'b' and 'c'. Then reply with the word finished.",
        ),
      );
      await ctx.waitFor(ctx.toolUse('echo'), 40000);
      await ctx.sleep(800);
      ctx.send(ctx.userMessage("One more thing: also call the echo tool with text 'extra'."));
      await ctx.waitFor((event) => event.type === 'result', 50000);
      await ctx.sleep(6000);
      ctx.end();
    },
  },

  // Item 5: a second user message while the model is writing (no tool).
  steertext: {
    tools: ['echo'],
    extra: STREAM_INPUT,
    wallMs: 80000,
    drive: async (ctx) => {
      ctx.send(ctx.userMessage('Count from 1 to 60, one number per line, nothing else.'));
      await ctx.waitFor(
        (event) => event.type === 'stream_event' && event.event.delta?.type === 'text_delta',
        40000,
      );
      await ctx.sleep(300);
      ctx.send(ctx.userMessage("Now call the echo tool with text 'late'."));
      await ctx.waitFor((event) => event.type === 'result', 50000);
      await ctx.sleep(12000);
      ctx.end();
    },
  },

  // Item 5: the interrupt control request while a tool call is running.
  interrupt: {
    tools: ['sleep', 'echo'],
    extra: STREAM_INPUT,
    wallMs: 80000,
    drive: async (ctx) => {
      ctx.send(
        ctx.userMessage(
          "Call the sleep tool with seconds=20. After it returns, call the echo tool with text 'one'.",
        ),
      );
      await ctx.waitFor(ctx.toolUse('sleep'), 40000);
      await ctx.sleep(1500);
      ctx.send({ type: 'control_request', request_id: 'measure-interrupt-1', request: { subtype: 'interrupt' } });
      await ctx.waitFor((event) => event.type === 'result', 20000);
      await ctx.sleep(1500);
      ctx.send(ctx.userMessage("Call the echo tool with text 'after-interrupt'. Then reply with the word finished."));
      await ctx.sleep(500);
      const next = ((count) => (event) => event.type === 'result' && ++count === 2)(0);
      await ctx.waitFor(next, 30000);
      await ctx.sleep(1000);
      ctx.end();
    },
  },

  // Item 7: a 40,000 character system prompt from a file.
  longfile: {
    tools: ['echo'],
    omit: ['--system-prompt'],
    prepare: ({ WORK, dry }) => {
      const file = path.join(WORK, 'long-system-prompt.txt');
      if (!dry) fs.writeFileSync(file, longPrompt());
      return { extra: ['--system-prompt-file', file] };
    },
    prompt: 'Say hello in one short sentence.',
  },

  // Item 7: the same text on the command line (Windows limit 32,767).
  longargv: {
    tools: ['echo'],
    system: longPrompt(),
    prompt: 'Say hello in one short sentence.',
  },

  // Item 8: an image part in a tool result.
  image: {
    tools: ['picture'],
    prepare: () => {
      const digit = String(1 + Math.floor(Math.random() * 9));
      const color = ['red', 'green', 'blue'][Math.floor(Math.random() * 3)];
      console.log(`# expected picture: digit ${digit}, colour ${color}`);
      return { serverArgs: ['--digit', digit, '--color', color] };
    },
    prompt:
      'Call the picture tool. Then tell me which digit the picture shows and what colour the digit is. If you received no picture, reply NO PICTURE.',
  },

  // Item 9: a tool added during the run with notifications/tools/list_changed.
  listchanged: {
    tools: ['add_tool', 'echo'],
    allowed: ['add_tool', 'echo', 'late_echo'],
    prompt:
      "First call the add_tool tool. After that, call the late_echo tool with text 'x'. If no late_echo tool is available to you, reply NOT AVAILABLE. Report what each call returned.",
  },

  // Item 9: the same, but the server answers add_tool only after the CLI has
  // fetched the new list (plus 300 ms).
  listchangedwait: {
    tools: ['add_tool', 'echo'],
    allowed: ['add_tool', 'echo', 'late_echo'],
    serverArgs: ['--add-wait'],
    prompt:
      "First call the add_tool tool. After that, call the late_echo tool with text 'x'. If no late_echo tool is available to you, reply NOT AVAILABLE. Report what each call returned.",
  },

  // Item 9: is the added tool offered later in the same turn (after one more
  // tool call), and in the next turn of the same process?
  listchangedturn: {
    tools: ['add_tool', 'echo'],
    allowed: ['add_tool', 'echo', 'late_echo'],
    serverArgs: ['--delay', '1500'],
    extra: STREAM_INPUT,
    wallMs: 80000,
    drive: async (ctx) => {
      ctx.send(
        ctx.userMessage(
          "First call the add_tool tool. In the next message call the echo tool with text 'wait'. After that, call the late_echo tool with text 'x' if such a tool is available to you; if it is not, reply NOT AVAILABLE.",
        ),
      );
      await ctx.waitFor((event) => event.type === 'result', 50000);
      await ctx.sleep(500);
      ctx.send(
        ctx.userMessage(
          "Now call the late_echo tool with text 'y' if such a tool is available to you; if it is not, reply STILL NOT AVAILABLE.",
        ),
      );
      const second = ((count) => (event) => event.type === 'result' && ++count === 2)(0);
      await ctx.waitFor(second, 40000);
      await ctx.sleep(500);
      ctx.end();
    },
  },

  // In passing: the stream when the process is killed during a tool call.
  kill: {
    tools: ['sleep'],
    wallMs: 60000,
    drive: async (ctx) => {
      ctx.send('Call the sleep tool with seconds=30.');
      ctx.end();
      await ctx.waitFor(ctx.toolUse('sleep'), 40000);
      await ctx.sleep(1500);
      ctx.kill();
    },
  },
};
