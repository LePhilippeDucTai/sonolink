// Decoding thread: owns the WebAssembly receiver so the page stays responsive.
import init, { WebReceiver } from "./pkg/sonolink_web.js";

const ready = init();
let receiver = null;
let lastStatus = 0;
// Messages are handled strictly in order, even though start awaits the module.
let chain = Promise.resolve();

function postStatus(force) {
  const now = performance.now();
  if (!force && now - lastStatus < 200) return;
  lastStatus = now;
  postMessage({ type: "status", status: JSON.parse(receiver.status()) });
}

function finishIfDone() {
  if (!receiver || !receiver.isDone()) return false;
  const status = JSON.parse(receiver.status());
  const error = receiver.error();
  if (error) {
    postMessage({ type: "error", message: error, status });
  } else {
    const data = receiver.fileData();
    postMessage(
      { type: "file", name: receiver.fileName(), sha256: receiver.fileSha256(), data, status },
      [data.buffer],
    );
  }
  receiver.free();
  receiver = null;
  return true;
}

async function handle(msg) {
  if (msg.type === "start") {
    await ready;
    if (receiver) receiver.free();
    receiver = new WebReceiver(msg.rate);
    postMessage({ type: "started" });
  } else if (msg.type === "samples") {
    if (!receiver) return;
    receiver.push(msg.samples);
    if (!finishIfDone()) postStatus(false);
  } else if (msg.type === "finish") {
    if (!receiver) return;
    receiver.finish();
    if (!finishIfDone()) {
      postStatus(true);
      postMessage({ type: "incomplete" });
      receiver.free();
      receiver = null;
    }
  } else if (msg.type === "stop") {
    if (receiver) receiver.free();
    receiver = null;
  }
}

onmessage = (event) => {
  chain = chain
    .then(() => handle(event.data))
    .catch((e) => postMessage({ type: "fatal", message: String(e && e.message ? e.message : e) }));
};
