import { classify, decodeText, formatSize, hexDump } from "./filetype.js";

const $ = (id) => document.getElementById(id);
const ui = {
  dot: $("dot"), state: $("state-text"), meter: $("meter-fill"), level: $("level-text"),
  transfer: $("transfer"), fileLine: $("file-line"), progress: $("progress"),
  progressText: $("progress-text"), profile: $("s-profile"), snr: $("s-snr"),
  err: $("s-err"), ppm: $("s-ppm"), alert: $("alert"), listen: $("listen-btn"),
  fileInput: $("file-input"), fileLabel: $("file-label"), files: $("files"),
};

const worker = new Worker("decoder-worker.js", { type: "module" });
let capture = null; // { context, stream, node }
let wakeLock = null;
let mode = "idle"; // idle | listening | decoding
let silentBlocks = 0;

const fr = (v, digits = 1) => v.toFixed(digits).replace(".", ",");

function setState(text, dotClass) {
  ui.state.textContent = text;
  ui.dot.className = "dot" + (dotClass ? " " + dotClass : "");
}

function showAlert(text) {
  ui.alert.textContent = text || "";
  ui.alert.hidden = !text;
}

function resetTransfer() {
  ui.transfer.hidden = true;
  ui.progress.value = 0;
  ui.meter.style.width = "0";
  ui.level.textContent = "Niveau du micro : –";
}

function setMode(next) {
  mode = next;
  ui.listen.textContent = mode === "listening" ? "Arrêter" : "Écouter";
  ui.listen.classList.toggle("stop", mode === "listening");
  ui.listen.disabled = mode === "decoding";
  ui.fileLabel.hidden = mode !== "idle";
}

// ---------- microphone ----------

async function startListening() {
  showAlert("");
  resetTransfer();
  if (!navigator.mediaDevices || !window.isSecureContext) {
    showAlert("Le micro n'est accessible que sur une page en HTTPS. Ouvre cette page avec une adresse https://.");
    return;
  }
  let stream;
  try {
    // Voice processing destroys the modem signal: ask for the raw microphone.
    stream = await navigator.mediaDevices.getUserMedia({
      audio: { echoCancellation: false, noiseSuppression: false, autoGainControl: false, channelCount: 1 },
    });
  } catch (e) {
    showAlert(e.name === "NotAllowedError"
      ? "Accès au micro refusé. Autorise le micro pour ce site dans les réglages de Safari, puis recharge la page."
      : `Micro indisponible : ${e.message}`);
    return;
  }
  const Ctx = window.AudioContext || window.webkitAudioContext;
  const context = new Ctx({ latencyHint: "playback" });
  await context.audioWorklet.addModule("capture-worklet.js");
  const source = context.createMediaStreamSource(stream);
  const node = new AudioWorkletNode(context, "sonolink-capture", {
    numberOfInputs: 1, numberOfOutputs: 1, channelCount: 1, channelCountMode: "explicit",
  });
  // The graph only runs when it reaches the destination: end it with a muted gain.
  const mute = context.createGain();
  mute.gain.value = 0;
  source.connect(node).connect(mute).connect(context.destination);
  if (context.state !== "running") await context.resume();

  worker.postMessage({ type: "start", rate: context.sampleRate });
  node.port.onmessage = (event) => {
    if (mode !== "listening") return;
    worker.postMessage({ type: "samples", samples: event.data }, [event.data.buffer]);
  };
  capture = { context, stream, node };
  silentBlocks = 0;
  setMode("listening");
  setState("En écoute…", "listening");
  try {
    wakeLock = await navigator.wakeLock?.request("screen");
  } catch { /* the screen may sleep; the user is told to keep it on */ }
}

function stopCapture() {
  if (capture) {
    capture.node.port.onmessage = null;
    capture.stream.getTracks().forEach((t) => t.stop());
    capture.context.close();
    capture = null;
  }
  wakeLock?.release().catch(() => {});
  wakeLock = null;
}

function stopListening() {
  stopCapture();
  worker.postMessage({ type: "stop" });
  setMode("idle");
  setState("Prêt");
}

ui.listen.addEventListener("click", () => {
  if (mode === "listening") stopListening();
  else if (mode === "idle") startListening().catch((e) => {
    stopCapture();
    setMode("idle");
    setState("Prêt");
    showAlert(`Impossible de démarrer l'écoute : ${e.message}`);
  });
});

// ---------- recording file ----------

ui.fileInput.addEventListener("change", async () => {
  const file = ui.fileInput.files[0];
  ui.fileInput.value = "";
  if (!file || mode !== "idle") return;
  showAlert("");
  resetTransfer();
  setMode("decoding");
  setState("Lecture de l'enregistrement…", "listening");
  try {
    const Ctx = window.AudioContext || window.webkitAudioContext;
    const context = new Ctx();
    const audio = await context.decodeAudioData(await file.arrayBuffer());
    context.close();
    const samples = audio.getChannelData(0);
    worker.postMessage({ type: "start", rate: audio.sampleRate });
    const block = 48000;
    for (let off = 0; off < samples.length; off += block) {
      worker.postMessage({ type: "samples", samples: samples.slice(off, off + block) });
    }
    worker.postMessage({ type: "finish" });
    setState("Décodage de l'enregistrement…", "listening");
  } catch (e) {
    setMode("idle");
    setState("Prêt");
    showAlert(`Enregistrement illisible : ${e.message}`);
  }
});

// ---------- decoder events ----------

function showStatus(s) {
  if (mode === "listening") {
    const width = Math.max(0, Math.min(1, (s.peakDb + 60) / 60));
    ui.meter.style.width = `${(width * 100).toFixed(0)}%`;
    ui.meter.classList.toggle("hot", s.peakDb > -1);
    ui.level.textContent = `Niveau du micro : ${fr(s.peakDb, 0)} dB`;
    silentBlocks = s.peakDb <= -110 ? silentBlocks + 1 : 0;
    if (s.peakDb > -1) showAlert("Le micro sature : baisse le volume de l'émetteur ou éloigne les appareils.");
    else if (silentBlocks > 15) showAlert("Le micro ne capte rien (silence numérique). Vérifie l'autorisation du micro.");
    else if (!ui.alert.hidden && s.framesGood > 0) showAlert("");
  }
  if (s.frames === 0) return;
  ui.transfer.hidden = false;
  ui.profile.textContent = s.profile ?? "–";
  ui.snr.textContent = s.framesGood ? `${fr(s.snrDb)} dB` : "–";
  ui.err.textContent = `${fr(100 * s.cwErr)} %`;
  ui.ppm.textContent = s.framesGood ? `${s.ppm >= 0 ? "+" : ""}${fr(s.ppm, 0)} ppm` : "–";
  if (s.framesGood === 0) {
    setState("Signal détecté, pas encore décodable", "bad");
    ui.fileLine.textContent = "";
    ui.progressText.textContent = "Rapproche les appareils ou utilise un profil plus robuste.";
    return;
  }
  setState("Réception en cours…", "receiving");
  if (s.needed > 0) {
    ui.fileLine.textContent = s.name ? `${s.name} · ${formatSize(s.size)}` : "";
    ui.progress.value = Math.min(1, s.packets / s.needed);
    ui.progressText.textContent = `${s.packets} paquets sur ${s.needed} nécessaires`;
  } else {
    ui.fileLine.textContent = "";
    ui.progress.removeAttribute("value");
    ui.progressText.textContent = `${s.packets} paquets reçus, en attente de l'en-tête du fichier`;
  }
}

function endTransfer() {
  stopCapture();
  setMode("idle");
  resetTransfer();
}

worker.onmessage = (event) => {
  const msg = event.data;
  if (msg.type === "status") {
    showStatus(msg.status);
  } else if (msg.type === "file") {
    endTransfer();
    setState("Fichier reçu et vérifié", "");
    addFile(msg.name, new Uint8Array(msg.data), msg.sha256, msg.status);
    navigator.vibrate?.(80);
  } else if (msg.type === "error") {
    endTransfer();
    setState("Échec de la réception", "bad");
    showAlert(`Le fichier reconstruit est invalide et a été rejeté : ${msg.message}`);
  } else if (msg.type === "incomplete") {
    endTransfer();
    setState("Enregistrement incomplet", "bad");
    showAlert("Cet enregistrement ne contient pas assez de données pour reconstruire le fichier.");
  } else if (msg.type === "fatal") {
    endTransfer();
    setState("Erreur du décodeur", "bad");
    showAlert(msg.message);
  }
};

worker.onerror = (event) => {
  endTransfer();
  setState("Erreur du décodeur", "bad");
  showAlert(`Le décodeur n'a pas pu démarrer : ${event.message || "erreur de chargement"}`);
};

// ---------- received files ----------

function renderPreview(container, kind, mime, bytes, url) {
  if (kind === "text") {
    const pre = document.createElement("pre");
    const text = decodeText(bytes) ?? "";
    const limit = 200_000;
    pre.textContent = text.length > limit ? text.slice(0, limit) + "\n… (aperçu tronqué)" : text;
    container.append(pre);
  } else if (kind === "image") {
    const img = document.createElement("img");
    img.src = url;
    img.alt = "Aperçu de l'image reçue";
    container.append(img);
  } else if (kind === "audio" || kind === "video") {
    const media = document.createElement(kind);
    media.controls = true;
    media.playsInline = true;
    media.src = url;
    container.append(media);
  } else if (kind === "pdf") {
    const p = document.createElement("p");
    p.className = "hint";
    p.textContent = "Document PDF : touche « Ouvrir » pour le lire.";
    container.append(p);
  } else {
    const p = document.createElement("p");
    p.className = "hint";
    p.textContent = "Pas d'aperçu pour ce type de fichier. Premiers octets :";
    const pre = document.createElement("pre");
    pre.className = "hex";
    pre.textContent = hexDump(bytes);
    container.append(p, pre);
  }
}

function addFile(name, bytes, sha256, status) {
  const { mime, kind } = classify(name, bytes);
  const blob = new Blob([bytes], { type: mime });
  const url = URL.createObjectURL(blob);
  const card = document.getElementById("file-template").content.firstElementChild.cloneNode(true);
  const q = (sel) => card.querySelector(sel);

  q(".file-name").textContent = name;
  const rate = status.transferS > 0 ? ` · ${fr(bytes.length / status.transferS, 0)} o/s en ${fr(status.transferS)} s` : "";
  q(".file-meta").textContent = `${formatSize(bytes.length)}${rate} · intégrité vérifiée`;
  renderPreview(q(".preview"), kind, mime, bytes, url);

  q(".open").href = url;
  q(".save").href = url;
  q(".save").download = name;
  const shareable = new File([bytes], name, { type: mime });
  if (navigator.canShare?.({ files: [shareable] })) {
    const share = q(".share");
    share.hidden = false;
    share.addEventListener("click", () => navigator.share({ files: [shareable] }).catch(() => {}));
  }

  q(".link-line").textContent =
    `Profil ${status.profile} · SNR ${fr(status.snrDb)} dB · erreurs de mots de code ${fr(100 * status.cwErr)} % · ` +
    `horloge ${fr(status.ppm, 0)} ppm${status.compressed ? " · compressé (zstd)" : ""}`;
  const bands = q(".bands");
  for (const [lo, hi, snr] of status.bands) {
    const row = document.createElement("div");
    row.className = "band";
    const label = document.createElement("span");
    label.textContent = `${lo / 1000}-${hi / 1000} kHz`;
    const bar = document.createElement("div");
    bar.className = "bar";
    const fill = document.createElement("i");
    fill.style.width = `${Math.max(0, Math.min(100, (snr / 30) * 100)).toFixed(0)}%`;
    bar.append(fill);
    const value = document.createElement("span");
    value.textContent = `${fr(snr)} dB`;
    row.append(label, bar, value);
    bands.append(row);
  }
  q(".sha").textContent = `SHA-256 ${sha256}`;

  ui.files.prepend(card);
  card.scrollIntoView({ behavior: "smooth", block: "start" });
}

setMode("idle");
