// A WebAssembly program in the place of the signer, for sign.test.sh: it makes
// an empty file called <name> in the directory it is given (none when <name>
// is empty) and exits with <status>.
//
//   node sign.test.wasm.mjs <name> <status> >program.wasm

const [name, status] = [Buffer.from(process.argv[2]), Number(process.argv[3])];
// Every number here is below 64, which LEB128 writes as the byte itself.
if (name.length > 63 || !(status >= 0 && status < 64)) throw new Error("usage: sign.test.wasm.mjs <name, up to 63 bytes> <status, up to 63>");
const [I32, I64, FUNC] = [0x7f, 0x7e, 0x60];
const vector = (...items) => [items.length, ...items.flat()];
const text = (value) => vector(...Buffer.from(value));
const section = (id, body) => {
  if (body.length > 127) throw new Error("a section too long for one byte");
  return [id, body.length, ...body];
};
const i32 = (value) => [0x41, value];
const PATH = 16;
const OPEN = [
  // path_open(the directory, 0, name, create | exclusive, may write, 0, 0, &fd)
  [i32(3), i32(0), i32(PATH), i32(name.length), i32(1 | 4), [0x42, 0xc0, 0x00], [0x42, 0x00], i32(0), i32(0), [0x10, 0], [0x1a]],
  // proc_exit(status)
  [i32(status), [0x10, 1]],
].flat(2);
const code = [0, ...OPEN, 0x0b];
const WASI = text("wasi_snapshot_preview1");
process.stdout.write(
  Buffer.from([
    ...[0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0],
    ...section(1, vector([FUNC, ...vector([I32], [I32], [I32], [I32], [I32], [I64], [I64], [I32], [I32]), ...vector([I32])], [FUNC, ...vector([I32]), 0], [FUNC, 0, 0])),
    ...section(2, vector([...WASI, ...text("path_open"), 0, 0], [...WASI, ...text("proc_exit"), 0, 1])),
    ...section(3, vector([2])),
    ...section(5, vector([0, 1])),
    ...section(7, vector([...text("memory"), 2, 0], [...text("_start"), 0, 2])),
    ...section(10, vector([code.length, ...code])),
    ...section(11, vector([0, ...i32(PATH), 0x0b, ...vector(...name)])),
  ]),
);
