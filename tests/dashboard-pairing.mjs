// Use only disposable machine homes. Exercise the shipped prompts against
// actual storage failures, including loss of the separate denial record.
import assert from "node:assert/strict";
import { mkdir, rename, rm } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "../shell-kit/conformance/fleet.mjs";

export async function pairingRecovery(t, browser, archive) {
  const office = await machine(t, { machineId: "office" });
  const studio = await machine(t, { machineId: "studio" });
  const open = async hub => {
    const { digest, manifest } = JSON.parse(hub.shell("install", archive, "--activate"));
    const proof = manifest.connect_report ? ["--reviewed-connect", manifest.tree_sha256] : [];
    hub.shell("install", archive, "--activate", "--approve", digest, ...proof);
    const page = await browser.newPage({ reducedMotion: "reduce" });
    t.after(() => page.close());
    page.setDefaultTimeout(8000);
    await page.addInitScript(() => window.addEventListener("orqella:shell-ready", () => { window.started = true; }));
    await hub.unlock(page);
    await page.waitForFunction(() => window.started);
    await page.locator("[data-view=settings]").press("Enter");
    await page.getByText("Advanced: manual pairing", { exact: true }).press("Enter");
    await page.getByText("No active pairings on this hub.").waitFor();
    return page;
  };
  const target = await open(studio);
  const page = await open(office);
  await target.getByRole("button", { name: "Create code on serving hub" }).press("Enter");
  const invite = target.getByText(/^Code .+ · expires in /);
  await invite.waitFor();
  await page.getByPlaceholder(/Target URL/).fill(studio.origin);
  const code = page.getByPlaceholder("Pairing code");
  await code.fill((await invite.innerText()).split(" ")[1]);
  await page.getByRole("button", { name: "Add machine", exact: true }).press("Enter");
  const revoke = page.getByRole("button", { name: "Revoke pairing", exact: true });
  await revoke.waitFor();
  assert.ok(!(await code.inputValue()), "A redeemed invitation must be cleared");
  const devices = join(office.home, "data/paired-devices.json");
  const history = join(office.home, "data/pairing-revocations.json");
  await rename(devices, devices + ".held");
  await mkdir(devices);
  await mkdir(history);
  const retry = page.getByRole("button", { name: "Retry revocation" });
  const respond = accept => page.once("dialog", dialog => accept ? dialog.accept() : dialog.dismiss());
  respond(true);
  await revoke.press("Enter");
  const warning = page.getByRole("alert").filter({ hasText: "Restarting may restore access" });
  await warning.waitFor();
  await page.getByRole("button", { name: "Refresh devices" }).press("Enter");
  await warning.waitFor();
  respond(false);
  await retry.press("Enter");
  await warning.waitFor();
  await rm(history, { recursive: true });
  respond(true);
  await retry.press("Enter");
  await page.getByRole("alert").filter({ hasText: "retry to finish removal" }).waitFor();
  await rm(devices, { recursive: true });
  await rename(devices + ".held", devices);
  respond(true);
  await retry.press("Enter");
  await page.getByText("No active pairings on this hub.").waitFor();
  await target.getByRole("button", { name: "Refresh devices" }).press("Enter");
  await target.getByRole("button", { name: "Revoke pairing", exact: true }).waitFor();
}
