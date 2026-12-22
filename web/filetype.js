// Decide how a received file can be shown, from its name and first bytes.

const BY_EXTENSION = {
  txt: "text/plain", md: "text/markdown", csv: "text/csv", json: "application/json",
  html: "text/html", htm: "text/html", xml: "application/xml", svg: "image/svg+xml",
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif",
  webp: "image/webp", heic: "image/heic", pdf: "application/pdf",
  mp3: "audio/mpeg", m4a: "audio/mp4", wav: "audio/wav", mp4: "video/mp4", mov: "video/quicktime",
  zip: "application/zip",
};

const MAGIC = [
  ["image/png", [0x89, 0x50, 0x4e, 0x47]],
  ["image/jpeg", [0xff, 0xd8, 0xff]],
  ["image/gif", [0x47, 0x49, 0x46, 0x38]],
  ["application/pdf", [0x25, 0x50, 0x44, 0x46]],
  ["application/zip", [0x50, 0x4b, 0x03, 0x04]],
];

function startsWith(bytes, prefix) {
  return bytes.length >= prefix.length && prefix.every((b, i) => bytes[i] === b);
}

/** Text if the bytes are valid UTF-8 without control characters other than whitespace. */
export function decodeText(bytes) {
  let text;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
  return /[\u0000-\u0008\u000b\u000e-\u001f]/.test(text) ? null : text;
}

/**
 * Returns `{ mime, kind }` where kind is one of
 * "text", "image", "audio", "video", "pdf", "binary".
 */
export function classify(name, bytes) {
  const ext = name.includes(".") ? name.split(".").pop().toLowerCase() : "";
  const magic = MAGIC.find(([, prefix]) => startsWith(bytes, prefix));
  let mime = magic ? magic[0] : BY_EXTENSION[ext];
  const isText = decodeText(bytes) !== null;
  if (!mime) mime = isText && bytes.length > 0 ? "text/plain" : "application/octet-stream";
  // A name that promises text but carries binary data is shown as binary.
  const textual = mime.startsWith("text/") || mime === "application/json" || mime === "application/xml";
  if (textual && !isText) mime = "application/octet-stream";

  let kind = "binary";
  if (mime === "image/svg+xml") kind = "text";
  else if (mime === "image/heic") kind = "binary";
  else if (mime.startsWith("image/")) kind = "image";
  else if (mime.startsWith("audio/")) kind = "audio";
  else if (mime.startsWith("video/")) kind = "video";
  else if (mime === "application/pdf") kind = "pdf";
  else if (textual) kind = "text";
  return { mime, kind };
}

/** Classic hex dump of the first bytes, for files with no better preview. */
export function hexDump(bytes, limit = 256) {
  const lines = [];
  for (let off = 0; off < Math.min(bytes.length, limit); off += 8) {
    const row = Array.from(bytes.subarray(off, Math.min(off + 8, bytes.length)));
    const hex = row.map((b) => b.toString(16).padStart(2, "0")).join(" ");
    const ascii = row.map((b) => (b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : ".")).join("");
    lines.push(`${off.toString(16).padStart(4, "0")}  ${hex.padEnd(23)}  ${ascii}`);
  }
  if (bytes.length > limit) lines.push("…");
  return lines.join("\n");
}

export function formatSize(n) {
  if (n < 1000) return `${n} octets`;
  if (n < 1e6) return `${(n / 1000).toFixed(1).replace(".", ",")} ko`;
  return `${(n / 1e6).toFixed(2).replace(".", ",")} Mo`;
}
