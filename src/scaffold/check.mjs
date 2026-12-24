// Embedded by `module check`. Only browser code comes from the module.
import { realpath, stat } from "node:fs/promises";
import { extname, join, relative, isAbsolute, sep } from "node:path";
import { pathToFileURL } from "node:url";
const { chromium } = await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href);
const root = process.argv[1];
process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
const fixture = JSON.parse(input);
const origin = "https://preview.invalid";
const assets = new Set([".html",".css",".js",".mjs",".png",".svg",".webp",".jpg",".jpeg",".woff",".woff2"]);
const csp = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; frame-src 'none'; worker-src 'none'; form-action 'none'; base-uri 'none'";
async function serve(route) {
  try {
    const url = new URL(route.request().url());
    if (url.origin !== origin || route.request().method() !== "GET") return route.abort();
    if (Object.hasOwn(fixture.styles, url.pathname))
      return route.fulfill({contentType:"text/css", body:fixture.styles[url.pathname]});
    const file = await realpath(join(root,decodeURIComponent(url.pathname)));
    const path = relative(root,file);
    if (isAbsolute(path) || path.split(sep).some(part => part.startsWith(".") || part === "data") ||
        !assets.has(extname(path)) || !(await stat(file)).isFile()) return route.abort();
    return route.fulfill({path:file, headers:{"Content-Security-Policy":csp}});
  } catch { return route.abort(); }
}

function install({id,name,version,permissions,surface}) {
  const listeners = [];
  let ctx;
  let scenario;
  const scenarios = ["denied","slow","empty","offline","return","restricted","changed"];
  window.previewState = next => {
    scenario = next;
    const restricted = next === "restricted";
    ctx = { node:{id:"local",name:"Studio-"+"LongName".repeat(10)},surface,client:"mobile",
      config:{},paused:next === "offline",standalone:restricted,
      module:{id,name,version,permissions, installation_id:next === "changed" ? "second" : "first",
        granted_permissions:next === "denied" ? [] : permissions.filter(p => !restricted || p === "node.metrics")} };
    for (const fn of listeners) fn(ctx);
  };
  window.previewState("denied");
  window.orqella = {
    ready(fn) { fn(ctx); },
    onContext(fn) { listeners.push(fn); },
    async call(method) {
      const start = scenario;
      if (start === "slow") await new Promise(resolve => setTimeout(resolve, 350));
      if (ctx.paused || start !== scenario) throw Error("Connection interrupted");
      if (method === "module.info") return ctx.module;
      if (method === "system.metrics" && ctx.module.granted_permissions.includes("node.metrics"))
        return start === "empty" ? {} : {cpu_percent:12,memory_total:100,memory_used:35};
      if (method === "storage.get" && ctx.module.granted_permissions.includes("storage")) return null;
      if (method === "backend.request" && ctx.module.granted_permissions.includes("backend") && start === "empty") return {};
      throw Error("Unavailable in preview");
    },
  };
  document.addEventListener("keydown", e => {
    if (e.altKey && scenarios[e.key - 1]) {
      e.preventDefault();
      window.previewState(scenarios[e.key - 1]);
    }
  });
}

function inspect(scenario) {
  const issues = new Set();
  const visible = el => el.getClientRects().length && getComputedStyle(el).visibility !== "hidden";
  const text = document.body.innerText.trim();
  if (!text && !document.querySelector("canvas,img,svg")) issues.add("blank surface: provide an empty state");
  if (document.documentElement.scrollWidth > innerWidth + 1) issues.add("horizontal overflow");
  for (const el of document.querySelectorAll("label,[role=dialog],.permission-row,[data-permission]"))
    if (visible(el) && el.clientWidth && el.scrollWidth > el.clientWidth + 1) issues.add("label or dialog overflows");
  for (const el of document.querySelectorAll("button,[role=button],a[href],input,select,textarea")) {
    if (!visible(el)) continue;
    const label = [el.getAttribute("aria-label"),el.title,el.innerText,
      ...[...(el.labels || [])].map(l => l.innerText),el.querySelector("img")?.alt,
      ... (el.getAttribute("aria-labelledby") || "").split(/\s+/).map(id => document.getElementById(id)?.innerText),
      el.matches("input[type=button],input[type=submit]") && el.value].filter(Boolean).join(" ").trim();
    if (!label) issues.add(`${el.tagName.toLowerCase()} missing accessible name`);
    if (scenario === "restricted" && !el.disabled && el.getAttribute("aria-disabled") !== "true" &&
        /^(download|save to device|open external app)\b/i.test(label)) issues.add("restricted action still enabled");
  }
  if (["denied","empty","return"].includes(scenario) &&
      ([...document.querySelectorAll("[aria-busy=true],.spinner,progress:not([value])")].some(visible) ||
       /^(loading|connecting|waiting)(…|\.{3})?$/im.test(text))) issues.add("still waiting: show recovery or an empty state");
  return [...issues];
}

const browser = await chromium.launch({headless:!fixture.preview, executablePath:process.env.CHROMIUM_PATH});
let failures = 0;
try {
  for (const [surface,file] of Object.entries(fixture.surfaces)) {
    if (!file) continue;
    const page = await browser.newPage({viewport:{width:320,height:680},serviceWorkers:"block",reducedMotion:"reduce"});
    page.setDefaultTimeout(5000);
    const problems = new Set();
    page.on("pageerror", () => problems.add("uncaught script error"));
    await page.context().route("**/*", serve);
    await page.addInitScript(install, {...fixture,styles:undefined,surface});
    await page.goto(`${origin}/${file.split("/").map(encodeURIComponent).join("/")}`);
    for (const scenario of ["denied","slow","empty","offline","return","restricted","changed"]) {
      if (scenario !== "denied") await page.evaluate(s => window.previewState(s),scenario);
      await page.waitForTimeout(scenario === "slow" ? 500 : 200);
      for (const issue of await page.evaluate(inspect,scenario)) problems.add(`${scenario}: ${issue}`);
    }
    for (const issue of problems) console.error(`${surface}: ${issue}`);
    failures += problems.size;
    console.log(`UI ${surface}: ${problems.size} findings (320px, simulated host)`);
    if (!fixture.preview) await page.close();
  }
  if (fixture.preview) {
    console.log("Alt+1 denied, 2 slow, 3 empty, 4 offline, 5 return, 6 restricted, 7 changed. Close all tabs to finish.");
    await Promise.all(browser.contexts().flatMap(c => c.pages()).map(p => p.waitForEvent("close",{timeout:0})));
  }
} finally { await browser.close(); }
if (failures) process.exitCode = 1;
