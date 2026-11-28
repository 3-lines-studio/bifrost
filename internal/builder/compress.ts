import { readFile, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { brotliCompress, constants, gzip } from "node:zlib";

const compressBrotli = promisify(brotliCompress);
const compressGzip = promisify(gzip);

type Request = { dir: string; paths: string[] };

const request: Request = JSON.parse(await Bun.stdin.text());
if (!request.dir) throw new Error("compress: dir is required");
if (!Array.isArray(request.paths)) throw new Error("compress: paths must be an array");

const concurrency = Math.max(1, Math.min(os.availableParallelism(), request.paths.length));
let nextIndex = 0;

async function worker() {
  for (;;) {
    const index = nextIndex++;
    if (index >= request.paths.length) return;
    const relative = request.paths[index];
    const file = path.join(request.dir, relative);
    const body = await readFile(file);
    const [br, gz] = await Promise.all([
      compressBrotli(body, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } }),
      compressGzip(body, { level: 9 }),
    ]);
    await Promise.all([
      writeFile(`${file}.br`, br),
      writeFile(`${file}.gz`, gz),
    ]);
  }
}

await Promise.all(Array.from({ length: concurrency }, () => worker()));
