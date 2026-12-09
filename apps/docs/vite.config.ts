// The docs site: a Vite multi-page build. Each page is Markdown in `pages/`; the `<slug>.html` files
// are empty entry stubs that the plugin below replaces with the rendered page inside the layout.
// Build for GitHub Pages with `vite build --base=/WordInk/` (all page links are relative).
import { readFileSync } from "node:fs";
import { basename, extname, join } from "node:path";
import { Marked, type Tokens } from "marked";
import { defineConfig, type Plugin } from "vite";
import { DOCS_DIR, PAGES, fillPlaceholders, release, snippet, type Release } from "./site.js";

const REPO_URL = "https://github.com/duketopceo/WordInk";
const LANGS: Record<string, string> = { ".html": "html", ".sh": "sh", ".ts": "ts", ".tsx": "tsx" };

function stripHtmlTags(text: string): string {
  let out = text;
  let prev = "";
  while (out !== prev) {
    prev = out;
    out = out.replace(/<[^>]+>/g, "");
  }
  return out;
}

function slugify(text: string): string {
  let slug = stripHtmlTags(text).toLowerCase().replace(/[^a-z0-9]+/g, "-");
  while (slug.startsWith("-")) slug = slug.slice(1);
  while (slug.endsWith("-")) slug = slug.slice(0, -1);
  return slug;
}

const marked = new Marked({
  gfm: true,
  renderer: {
    heading(this: { parser: { parseInline(t: Tokens.Heading["tokens"]): string } }, { tokens, depth, text }: Tokens.Heading) {
      const id = slugify(text);
      return `<h${depth} id="${id}"><a class="anchor" href="#${id}">${this.parser.parseInline(tokens)}</a></h${depth}>\n`;
    },
  },
});

/** `@include snippets/<file>` on its own line becomes a fenced code block of that file. */
function expandIncludes(md: string, r: Release): string {
  return md.replace(/^@include snippets\/(\S+)$/gm, (_, file: string) => {
    const lang = LANGS[extname(file)] ?? "";
    return `\`\`\`${lang}\n${snippet(file, r)}\n\`\`\``;
  });
}

/** The proposal mark (assets/brand/logo.svg): bars follow the text colour, the nib the accent. */
const MARK = `<svg class="mark" viewBox="0 0 32 32" width="24" height="24" aria-hidden="true"><rect x="5" y="11" width="4" height="10" rx="2"/><rect x="23" y="11" width="4" height="10" rx="2"/><path class="nib" d="M14 6a2 2 0 0 1 4 0v14l-2 8-2-8z" stroke-linejoin="round" stroke-width="0.5"/></svg>`;

function layout(slug: string, body: string, rel: Release): string {
  const page = PAGES.find((p) => p.slug === slug);
  if (!page) throw new Error(`No docs page "${slug}" in site.ts`);
  const nav = PAGES.map(
    (p) => `<a href="${p.slug === "index" ? "./" : `${p.slug}.html`}"${p.slug === slug ? ' aria-current="page"' : ""}>${p.nav}</a>`,
  ).join("\n        ");
  const banner =
    rel.webVersion === "0.0.0"
      ? `<p class="prerelease">Pre-release: the packages are not on npm yet, so versions below read 0.0.0.</p>\n`
      : "";
  return `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>${page.title}</title>
    <meta name="description" content="WordInk: open-source, provider-agnostic push-to-talk dictation for any web app." />
    <link rel="icon" type="image/svg+xml" href="favicon.svg" />
    <meta name="theme-color" content="#0b0e12" media="(prefers-color-scheme: dark)" />
    <meta name="theme-color" content="#f8f9fa" media="(prefers-color-scheme: light)" />
    <link rel="stylesheet" href="/src/style.css" />
    <script type="module" src="/src/main.ts"></script>
  </head>
  <body>
    <header class="top">
      <a class="brand" href="./">${MARK}<span>WordInk</span></a>
      <a class="gh" href="${REPO_URL}">GitHub</a>
    </header>
    <div class="shell">
      <nav class="side" aria-label="Docs">
        ${nav}
      </nav>
      <main class="content">
${banner}${body}
      </main>
    </div>
    <footer class="foot">MIT licensed. No WordInk servers, no telemetry.</footer>
  </body>
</html>`;
}

function docsPages(): Plugin {
  let rel: Release | undefined;
  return {
    name: "wordink-docs-pages",
    async configResolved(config) {
      rel = await release({ checkCdn: config.command === "build" });
    },
    configureServer(server) {
      server.watcher.add([join(DOCS_DIR, "pages"), join(DOCS_DIR, "snippets")]);
      server.watcher.on("change", (file) => {
        if (file.endsWith(".md") || file.includes("snippets")) server.ws.send({ type: "full-reload" });
      });
    },
    transformIndexHtml: {
      order: "pre",
      handler(_html, ctx) {
        if (!rel) throw new Error("release info not loaded");
        const slug = basename(ctx.filename, ".html");
        const md = readFileSync(join(DOCS_DIR, "pages", `${slug}.md`), "utf8");
        const html = marked.parse(expandIncludes(fillPlaceholders(md, rel), rel), { async: false });
        return layout(slug, html, rel);
      },
    },
  };
}

export default defineConfig({
  plugins: [docsPages()],
  // The local engine's worker is an ES module that imports transformers.js.
  worker: { format: "es" },
  optimizeDeps: { exclude: ["@wordink/local"] },
  build: {
    target: "es2022",
    rollupOptions: { input: Object.fromEntries(PAGES.map((p) => [p.slug, join(DOCS_DIR, `${p.slug}.html`)])) },
  },
});
