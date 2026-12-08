/**
 * 生成一个**自建工坊源**（本地目录形态），用来在真机上验工坊链路：
 *
 *   node tools/workshop-source.mjs [输出目录]
 *
 * 产出：
 *   <dir>/index.json            签名索引
 *   <dir>/index.sig             ed25519(index.json 字节原样) 十六进制
 *   <dir>/packages/…zip         baka.package.json + 签名 + 载荷（ZIP stored，无压缩）
 *   <dir>/public-key.txt        要填进「添加源」的公钥（64 位十六进制）
 *
 * 为什么用 stored 而不是 deflate：这只源是夹具，包只有几 KB；不压能让这里不引第三方 zip 库，
 * 也让"包里每个字节是什么"一眼可查。真源照 `DESIGN.md` §10.1 打包即可。
 */
import { createHash, generateKeyPairSync, sign } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const out = resolve(process.argv[2] ?? 'demo-workshop');
const sourceId = 'era-community';
const packId = 'extra-voices';
const packVersion = '1.2.0';

/* ------------------------------- ed25519 ------------------------------- */

const { privateKey, publicKey } = generateKeyPairSync('ed25519');
const spki = publicKey.export({ format: 'der', type: 'spki' });
const rawPublic = spki.subarray(spki.length - 32);
const publicHex = rawPublic.toString('hex');
const signHex = (bytes) => sign(null, bytes, privateKey).toString('hex');

/* --------------------------------- ZIP --------------------------------- */

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i += 1) {
    let value = i;
    for (let bit = 0; bit < 8; bit += 1) {
      value = value & 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
    }
    table[i] = value >>> 0;
  }
  return table;
})();

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) crc = CRC_TABLE[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

function storedZip(entries) {
  const locals = [];
  const central = [];
  let offset = 0;
  for (const [name, content] of entries) {
    const nameBytes = Buffer.from(name, 'utf8');
    const data = Buffer.isBuffer(content) ? content : Buffer.from(content, 'utf8');
    const crc = crc32(data);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6); // UTF-8 名字
    local.writeUInt16LE(0, 8); // stored
    local.writeUInt16LE(0, 10);
    local.writeUInt16LE(0, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBytes.length, 26);
    local.writeUInt16LE(0, 28);
    locals.push(local, nameBytes, data);

    const head = Buffer.alloc(46);
    head.writeUInt32LE(0x02014b50, 0);
    head.writeUInt16LE(20, 4);
    head.writeUInt16LE(20, 6);
    head.writeUInt16LE(0x0800, 8);
    head.writeUInt16LE(0, 10);
    head.writeUInt16LE(0, 12);
    head.writeUInt16LE(0, 14);
    head.writeUInt32LE(crc, 16);
    head.writeUInt32LE(data.length, 20);
    head.writeUInt32LE(data.length, 24);
    head.writeUInt16LE(nameBytes.length, 28);
    head.writeUInt16LE(0, 30);
    head.writeUInt16LE(0, 32);
    head.writeUInt16LE(0, 34);
    head.writeUInt16LE(0, 36);
    head.writeUInt32LE(0, 38);
    head.writeUInt32LE(offset, 42);
    central.push(head, nameBytes);

    offset += local.length + nameBytes.length + data.length;
  }
  const centralBytes = Buffer.concat(central);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(0, 4);
  end.writeUInt16LE(0, 6);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(centralBytes.length, 12);
  end.writeUInt32LE(offset, 16);
  end.writeUInt16LE(0, 20);
  return Buffer.concat([...locals, centralBytes, end]);
}

/* -------------------------------- 内容 -------------------------------- */

const payloadName = 'erb/EXTRA/KOUJOU.ERB';
const payload = '@SYSTEM_TITLE\nPRINTL 「追加口上」样例\nPRINTL 这只包只用来验证工坊链路。\n';
const payloadBytes = Buffer.from(payload, 'utf8');

const manifest = {
  schemaVersion: 1,
  id: packId,
  name: '追加口上（样例）',
  version: packVersion,
  kind: 'script',
  gameId: 'eratw',
  author: 'demo',
  description: '演示用工坊包：只写一个 ERB 文件，用来确认签名、索引、落盘三步都对。',
  loadOrder: 20,
  files: [
    {
      rootId: 'erb',
      path: 'EXTRA/KOUJOU.ERB',
      sha256: createHash('sha256').update(payloadBytes).digest('hex'),
      size: payloadBytes.length,
    },
  ],
};
const manifestBytes = Buffer.from(JSON.stringify(manifest, null, 2), 'utf8');

const archive = storedZip([
  ['baka.package.json', manifestBytes],
  ['baka.package.sig', signHex(manifestBytes)],
  [payloadName, payloadBytes],
]);

const index = {
  schemaVersion: 1,
  source: sourceId,
  generatedAt: new Date().toISOString(),
  packages: [
    {
      id: packId,
      name: manifest.name,
      version: packVersion,
      kind: 'script',
      gameId: 'eratw',
      description: manifest.description,
      author: 'demo',
      tags: ['口上', '样例'],
      downloadUrl: `packages/${packId}-${packVersion}.zip`,
      sha256: createHash('sha256').update(archive).digest('hex'),
      size: archive.length,
      loadOrder: 20,
      requires: [],
      conflicts: [],
    },
  ],
};
const indexBytes = Buffer.from(JSON.stringify(index, null, 2), 'utf8');

mkdirSync(join(out, 'packages'), { recursive: true });
writeFileSync(join(out, 'index.json'), indexBytes);
writeFileSync(join(out, 'index.sig'), signHex(indexBytes));
writeFileSync(join(out, 'packages', `${packId}-${packVersion}.zip`), archive);
writeFileSync(join(out, 'public-key.txt'), `${publicHex}\n`);

console.log(`源目录：${out}`);
console.log(`标识：${sourceId}`);
console.log(`公钥：${publicHex}`);
