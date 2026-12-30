// Disposable OQR2 register for the compatibility test. The real endpoints
// still verify and decrypt records. This process has no network client.
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const input = fs.readFileSync(0);
if (input.subarray(0, 4).toString() !== "OQR2" || input.length < 1990 || input.length > 1990 + 16384)
  process.exit(1);
const name = createHash("sha256").update(input.subarray(6, 1990)).digest("hex");
const file = `${__dirname}/register/${name}`;
if (input.length > 1990) {
  // One stable offer address, independent answer addresses. Count each
  // sequence once and let concurrent readers see a complete record.
  const body = input.subarray(1990);
  const pending = `${file}.${body.readBigUInt64BE(19)}`;
  fs.writeFileSync(pending, body, { flag: "wx" });
  fs.linkSync(pending, `${pending}.new`);
  fs.renameSync(`${pending}.new`, file);
  process.stdout.write(Buffer.alloc(2));
} else if (fs.existsSync(file)) {
  const body = fs.readFileSync(file);
  const header = Buffer.alloc(2);
  header.writeUInt16BE(body.length);
  process.stdout.write(Buffer.concat([header, body]));
} else {
  process.stdout.write(Buffer.from([255, 255]));
}
