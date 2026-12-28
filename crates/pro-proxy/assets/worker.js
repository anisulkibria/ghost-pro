// Passes some folders of this website on to a Vuuut site on another server.
// Everything else goes to the website as before.

// Where the Vuuut site is.
const VUUUT = "https://vuuut.example.com";

// What this Worker proves itself with. Keep it to yourself.
const KEY = "";

// Folders that belong to Vuuut.
const FOLDERS = ["blog", "vuuut"];

// Folders Vuuut needs for its pictures, styles and sign-in. When it has
// nothing at an address in one of these, this website is asked instead.
const SHARED = ["content", "assets", "public", "members"];

const inside = (path, folders) =>
  folders.some((folder) => path === `/${folder}` || path.startsWith(`/${folder}/`));

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const own = inside(url.pathname, FOLDERS);
    // Vuuut's lists of pages for search engines: /sitemap-posts.xml and others.
    const shared = inside(url.pathname, SHARED) || /^\/sitemap-[a-z-]+\.xml$/.test(url.pathname);
    if (!own && !shared) return fetch(request);

    const headers = new Headers(request.headers);
    const visitor = request.headers.get("CF-Connecting-IP") || "";
    headers.set("X-Vuuut-Key", (env && env.VUUUT_KEY) || KEY);
    headers.set("X-Vuuut-Visitor", visitor);
    headers.set("X-Forwarded-For", visitor);
    headers.set("X-Forwarded-Host", url.host);
    headers.set("X-Forwarded-Proto", url.protocol.replace(":", ""));

    const ask = () =>
      fetch(VUUUT + url.pathname + url.search, {
        method: request.method,
        headers,
        body: request.body,
        redirect: "manual",
      });
    const reads = request.method === "GET" || request.method === "HEAD";
    if (own || !reads) return ask();

    // A shared folder: this website's own files keep working in it, even
    // while Vuuut cannot be reached.
    const answer = await ask().catch(() => null);
    return !answer || answer.status === 404 || answer.status >= 502 ? fetch(request) : answer;
  },
};
