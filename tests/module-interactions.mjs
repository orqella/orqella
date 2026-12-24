import assert from "node:assert/strict";
import test from "node:test";
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { mkdtemp, writeFile, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";

test("optional UI checks exercise each surface and fail on inaccessible or unavailable actions", async t => {
  const root = await mkdtemp(join(tmpdir(), "module-preview-"));
  t.after(() => rm(root, {force:true,recursive:true}));
  const run = (...args) => spawnSync(process.env.ORQELLA_TEST_DAEMON,["module",...args],{
    cwd:root,encoding:"utf8",timeout:30000,
    env:{PATH:process.env.PATH,HOME:root,ORQELLA_HOME:join(root,"hub"),
      PLAYWRIGHT_MODULE:process.env.PLAYWRIGHT_MODULE,CHROMIUM_PATH:process.env.CHROMIUM_PATH},
  });
  const create = run("new","demo","--surface","both");
  assert.equal(create.status,0,create.stderr);
  const manifest = join(root,"demo/module.toml");
  await writeFile(manifest,`settings = "ui/settings.html"\n${await readFile(manifest,"utf8")}`);
  const settings = join(root,"demo/ui/settings.html");
  await writeFile(settings,`<button></button><button>Download</button><label style="display:block;width:30px">instances.export:disk.summary.v1</label><div class="spinner">Loading…</div>`);
  assert.equal(run("check","demo").status,0);
  const bad = run("check","demo","--interactions");
  assert.equal(bad.status,1,bad.stderr);
  for (const issue of ["missing accessible name","restricted action","label or dialog overflows","still waiting"])
    assert.ok(bad.stderr.includes(issue),bad.stderr);
  await writeFile(settings,`<p>No files available.</p><button aria-label="Refresh">↻</button>`);
  const good = run("check","demo","--interactions");
  assert.equal(good.status,0,good.stderr);
  for (const surface of ["page","overview","settings"]) assert.ok(good.stdout.includes(`UI ${surface}: 0 findings`));
  await writeFile(settings,"<main></main>");
  assert.match(run("check","demo","--interactions").stderr,/blank surface/);
});
