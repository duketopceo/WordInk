// Static server for the @wordink/local e2e page, on 127.0.0.1:
//   /e2e/, /test/fixtures/  files from packages/local
//   /ort/                   onnxruntime-web runtime files (self-hosted, so no CDN in the test)
//   /hf/<path>              read-through proxy to https://huggingface.co/<path>, cached on disk under
//                           $WORDINK_MODEL_CACHE (default ~/.cache/wordink-models) so reruns skip the download
import { createServer } from "node:http";
import https from "node:https";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { realpathSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const port = Number(process.argv[2] ?? 4319);
const modelCache = process.env.WORDINK_MODEL_CACHE ?? join(homedir(), ".cache", "wordink-models");
// onnxruntime-web is a dependency of transformers.js; pnpm puts it next to it.
const transformers = realpathSync(join(root, "node_modules", "@huggingface", "transformers"));
const ortDist = join(transformers, "..", "..", "onnxruntime-web", "dist");

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".wasm": "application/wasm",
  ".json": "application/json",
  ".wav": "audio/wav",
};

/** In-flight Hub downloads, so browsers loading the same file in parallel share one fetch. */
const downloads = new Map();

/** Only allow read-through paths on the public Hub (blocks scheme/userinfo tricks). */
function hubRelPath(raw) {
  const stripped = raw.replace(/^\/+/, "");
  if (
    !stripped ||
    stripped.includes("..") ||
    stripped.includes("\\") ||
    /[\0\r\n]/.test(stripped) ||
    /^https?:/i.test(stripped) ||
    stripped.includes("@")
  ) {
    throw Object.assign(new Error("bad hub path"), { status: 400 });
  }
  return stripped;
}

function hubHttpsPath(rel) {
  return `/${rel.split("/").map(encodeURIComponent).join("/")}`;
}

function fetchHub(rel) {
  const hubPath = hubHttpsPath(rel);
  return new Promise((resolve, reject) => {
    const req = https.request(
      {
        hostname: "huggingface.co",
        path: hubPath,
        method: "GET",
      },
      (res) => {
        if ((res.statusCode ?? 500) < 200 || (res.statusCode ?? 500) >= 300) {
          reject(Object.assign(new Error(`hub ${res.statusCode}`), { status: res.statusCode ?? 502 }));
          res.resume();
          return;
        }
        const chunks = [];
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("end", () => resolve(Buffer.concat(chunks)));
      },
    );
    req.on("error", reject);
    req.end();
  });
}

async function fromHub(path) {
  const rel = hubRelPath(path);
  const file = join(modelCache, rel);
  try {
    return await readFile(file);
  } catch {
    let download = downloads.get(rel);
    if (!download) {
      download = (async () => {
        const body = await fetchHub(rel);
        await mkdir(dirname(file), { recursive: true });
        await writeFile(`${file}.part`, body);
        await rename(`${file}.part`, file);
        return body;
      })().finally(() => downloads.delete(rel));
      downloads.set(rel, download);
    }
    return download;
  }
}

createServer(async (req, res) => {
  const path = normalize(decodeURIComponent(new URL(req.url ?? "/", "http://x").pathname));
  if (path.includes("..")) {
    res.writeHead(400).end();
    return;
  }
  try {
    let body;
    if (path.startsWith("/hf/")) body = await fromHub(path.slice(4));
    else if (path.startsWith("/ort/")) body = await readFile(join(ortDist, path.slice(5)));
    else if (path.startsWith("/e2e/") || path.startsWith("/test/fixtures/")) body = await readFile(join(root, path));
    else throw Object.assign(new Error("not found"), { status: 404 });
    res
      .writeHead(200, {
        "content-type": TYPES[extname(path)] ?? "application/octet-stream",
        "content-length": body.length,
        "cache-control": "no-store",
      })
      .end(body);
  } catch (err) {
    res.writeHead(err.status ?? 404).end("not found");
  }
}).listen(port, "127.0.0.1");
