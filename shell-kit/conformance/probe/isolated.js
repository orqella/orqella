// Independent protocol-1 test host. Only the sample page and its styles
// are supported. Neither incoming URLs nor method names select a hub route.
export function isolatedProbe(adapter, machine, module, request, projection) {
  const target = machine.id;
  const remote = target === "peer";
  if ((!remote && target !== "local") || module.id !== "sample" ||
      !/^m-[a-f0-9]{16}$/.test(module.browser_origin_id)) throw new Error("Invalid probe target");
  const partition = crypto.randomUUID().replaceAll("-", "").slice(0, 24);
  const nonce = crypto.randomUUID();
  const url = new URL("/module-bootstrap.html", location.href);
  url.hostname = `${module.browser_origin_id}-${partition}.modules.orqella.localhost`;
  url.search = new URLSearchParams({ module: "sample", nonce, surface: "page", ...(remote && { node: target }) });
  url.hash = `__orqella_frame=${nonce}`;
  const frame = document.createElement("iframe");
  frame.title = target;
  frame.sandbox = "allow-scripts allow-same-origin";
  frame.src = url.href;
  const lifetime = new AbortController();
  const { signal } = lifetime;
  let contextPort, broker, booting = false;
  const pending = new Map();
  const styles = new Map([["/assets/theme.css", "/assets/themes/current.css"],
    ["/assets/themes/current.css", "/assets/themes/current.css"], ["/assets/module.css", "/assets/module.css"]]);
  async function relay({ data }) {
    const { type, id, path, method } = data ?? {};
    if (typeof id !== "string" || !id || id.length > 128 || signal.aborted) return;
    if (type === "request.cancel") return pending.get(id)?.abort();
    if (type !== "http.request" || pending.has(id)) return;
    const response = { type: "http.response", id, status: 403, body: null, headers: {} };
    if (method !== "GET" || !styles.has(path) || pending.size >= 32) return broker.postMessage(response);
    const job = new AbortController();
    pending.set(id, job);
    try {
      const resource = await fetch(styles.get(path), { redirect: "error", cache: "no-store",
        signal: AbortSignal.any([signal, job.signal, AbortSignal.timeout(5000)]) });
      if (!resource.ok || !resource.headers.get("content-type")?.startsWith("text/css")) throw new Error();
      const body = await resource.arrayBuffer();
      Object.assign(response, { body, status: 200, headers: { "content-type": "text/css" } });
    } catch { response.status = 502; }
    finally { pending.delete(id); }
    if (!signal.aborted && !job.signal.aborted) broker.postMessage(response, response.body ? [response.body] : []);
  }
  async function rpc({ data }) {
    if (data?.type !== "orqella:request" || data.nonce !== nonce || signal.aborted) return;
    const response = { type: "orqella:response", id: data.id, ok: false, error: "Unsupported action" };
    if (data.method === "module.info") {
      try {
        const reply = await request(`/api/v1/nodes/${target}/modules/sample/rpc`, {
          method: "POST", signal, body: JSON.stringify({ method: "module.info", params: {}, instance_id: module.instance_id }),
        });
        if (!reply.ok || reply.result.id !== "sample") throw new Error();
        const { id, version, name, node_scope } = reply.result;
        if (!signal.aborted) contextPort.postMessage({ type: response.type, id: data.id, ok: true, result: { id, version, name, node_scope } });
        return;
      } catch { response.error = "RPC failed"; }
    }
    if (!signal.aborted) contextPort.postMessage(response);
  }
  window.addEventListener("message", async ({ origin, source, data, ports }) => {
    if (!frame.isConnected || source !== frame.contentWindow || origin !== url.origin || data?.nonce !== nonce) return;
    if (data.type === "orqella:module-bootstrap" && !booting && ports[0] && data.module === "sample" &&
        data.surface === "page" && data.node === (remote ? target : "") && !data.inline) {
      booting = true;
      try {
        const page = await fetch(remote ? "/n/peer/m/sample/" : "/m/sample/", {
          headers: { "X-Orqella": "1" }, signal, redirect: "error", cache: "no-store",
        });
        if (!page.ok || !page.headers.get("content-type")?.startsWith("text/html")) throw new Error();
        const html = await page.text();
        if (!signal.aborted) ports[0].postMessage({ type: "orqella:module-document", html });
      } catch {
        if (!signal.aborted) ports[0].postMessage({ type: "orqella:module-error", error: "Unavailable" });
      } finally { ports[0].close(); }
    } else if (data.type === "orqella:module-broker" && booting && !broker && data.module === "sample" && ports[0]) {
      broker = ports[0];
      broker.onmessage = relay;
    } else if (data.type === "orqella:frame-ready" && broker && !contextPort) {
      const { port1, port2 } = new MessageChannel();
      contextPort = port1;
      port1.onmessage = rpc;
      source.postMessage({ type: "orqella:init" }, origin, [port2]);
      const node = { id: "local", name: machine.name, online: machine.online, ...(remote && { remote: true }) };
      port1.postMessage({ type: "orqella:context", context: {
        module: projection, node, nodes: [node], surface: "page",
        config: module.config, client: adapter.client, origin: location.origin, ws_token: "", theme: "dark", theme_id: "nocturne",
      } });
    }
  }, { signal });
  document.body.append(frame);
  const unregister = adapter.registerFrame?.({ frame, kind: "module", origin: url.origin });
  function close() {
    if (signal.aborted) return;
    lifetime.abort();
    contextPort?.postMessage({ type: "orqella:disconnected" });
    broker?.postMessage({ type: "orqella:module-broker-error", error: "Module disconnected." });
    contextPort?.close();
    broker?.close();
    unregister?.();
    frame.remove();
  }
  window.addEventListener("pagehide", close, { signal });
  (window.views ??= {})[target] = { dispose: close };
}
