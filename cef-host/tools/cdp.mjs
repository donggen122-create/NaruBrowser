// Minimal CDP helper for PoC measurements (debug runs only, 127.0.0.1).
//   node cdp.mjs <port> targets
//   node cdp.mjs <port> eval <target-url-substring> <expression> [--gesture]
//   node cdp.mjs <port> shot <target-url-substring> <png-path>
//   node cdp.mjs <port> open <url>
//   node cdp.mjs <port> click <target-url-substring> <css-selector>   (real mouse event)
//   node cdp.mjs <port> browser <method> [json-params]
import { writeFileSync } from "node:fs";

const [port, command, ...rest] = process.argv.slice(2);
const base = `http://127.0.0.1:${port}`;

async function targets() {
  return (await fetch(`${base}/json/list`)).json();
}

function connect(url) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(url);
    let next = 1;
    const pending = new Map();
    socket.onopen = () => resolve({
      send(method, params = {}, sessionId) {
        const id = next++;
        socket.send(JSON.stringify({ id, method, params, sessionId }));
        return new Promise((ok, fail) => pending.set(id, { ok, fail }));
      },
      close() { socket.close(); },
    });
    socket.onerror = () => reject(new Error(`cannot connect ${url}`));
    socket.onmessage = (event) => {
      const message = JSON.parse(event.data);
      const waiter = pending.get(message.id);
      if (!waiter) return;
      pending.delete(message.id);
      if (message.error) waiter.fail(new Error(JSON.stringify(message.error)));
      else waiter.ok(message.result);
    };
  });
}

async function pick(match) {
  const list = await targets();
  const target = list.find((item) => item.url.includes(match) || item.id === match);
  if (!target) throw new Error(`no target matching ${match}; have: ${list.map((t) => `${t.type}:${t.url}`).join(" | ")}`);
  return target;
}

async function evaluate(client, expression, userGesture = false) {
  const result = await client.send("Runtime.evaluate", {
    expression, awaitPromise: true, returnByValue: true, userGesture,
  });
  if (result.exceptionDetails) {
    return { exception: result.exceptionDetails.exception?.description ?? result.exceptionDetails.text };
  }
  return result.result.value;
}

async function main() {
  if (command === "targets") {
    for (const t of await targets()) console.log(`${t.type}\t${t.id}\t${t.url}\t${t.title}`);
    return;
  }
  if (command === "open") {
    const response = await fetch(`${base}/json/new?${encodeURIComponent(rest[0])}`, { method: "PUT" });
    console.log(response.status, await response.text());
    return;
  }
  if (command === "browser") {
    const version = await (await fetch(`${base}/json/version`)).json();
    const client = await connect(version.webSocketDebuggerUrl);
    console.log(JSON.stringify(await client.send(rest[0], rest[1] ? JSON.parse(rest[1]) : {}), null, 2));
    client.close();
    return;
  }
  const target = await pick(rest[0]);
  const client = await connect(target.webSocketDebuggerUrl);
  try {
    if (command === "eval") {
      console.log(JSON.stringify(await evaluate(client, rest[1], rest.includes("--gesture")), null, 2));
    } else if (command === "shot") {
      const { data } = await client.send("Page.captureScreenshot", { format: "png" });
      writeFileSync(rest[1], Buffer.from(data, "base64"));
      console.log(`saved ${rest[1]}`);
    } else if (command === "click") {
      const box = await evaluate(client, `(() => { const r = document.querySelector(${JSON.stringify(rest[1])}).getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`);
      if (!box || box.exception) throw new Error(`selector not found: ${rest[1]}`);
      for (const type of ["mousePressed", "mouseReleased"]) {
        await client.send("Input.dispatchMouseEvent", { type, x: box.x, y: box.y, button: "left", clickCount: 1 });
      }
      console.log(`clicked ${rest[1]} at ${Math.round(box.x)},${Math.round(box.y)}`);
    } else {
      throw new Error(`unknown command ${command}`);
    }
  } finally {
    client.close();
  }
}

main().then(() => process.exit(0), (error) => { console.error(String(error)); process.exit(1); });
