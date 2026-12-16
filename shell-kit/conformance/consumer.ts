// Type-only conformance fixture; never execute it or publish its inputs.
import type { Session } from "../kit.js";
import { call, type Channel } from "../contracts/client.js";

export async function preview(hub: Session, body: Channel) {
  const receipt = await call(hub, "products.publisher", { body });
  const { manifest, revision } = receipt.review;
  const approval = { digest: receipt.digest };
  const product: string = manifest.product.id;
  const check = await hub.availability({ feature: "shell.products" });
  return { product, check, approve: () => call(hub, "products.publisher", { body, review: approval }), revision };
}

export async function invalid(hub: Session, body: Channel, digest: string, revision: string) {
  // @ts-expect-error archive proof cannot approve a publisher
  await call(hub, "products.publisher", { body, review: { digest, revision } });
  // @ts-expect-error a package requires a revision as well as a digest
  await call(hub, "products.package", { body: new Uint8Array(1), review: { digest } });
  // @ts-expect-error peer module settings require the original revision
  await call(hub, "nodes.config.checked", { params: { node: "peer", id: "a" }, body: { changes: { enabled: false } } });
  // @ts-expect-error the cursor is mandatory
  await call(hub, "nodes.moduleAccess", { params: { node: "peer" } });
  // @ts-expect-error local administrator operations aren't in this client
  await call(hub, "keys.add", {});
}
