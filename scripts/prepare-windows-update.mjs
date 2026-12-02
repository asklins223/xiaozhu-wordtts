import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { copyFile, mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';

const [bundles, destination, version, baseVersion] = process.argv.slice(2);
if (!bundles || !destination || !version) throw new Error('缺少 Windows 产物、目标目录或版本号');

const feed = JSON.parse((await readFile(path.join(bundles, 'releases.win.json'), 'utf8')).replace(/^\uFEFF/, ''));
const assets = feed.Assets.filter(asset => asset.Version === version);
const full = assets.find(asset => asset.Type === 'Full');
const delta = assets.find(asset => asset.Type === 'Delta');
const safeName = /^[A-Za-z0-9][A-Za-z0-9.-]*\.nupkg$/;
if (!full || !safeName.test(full.FileName) || (await stat(path.join(bundles, full.FileName))).size !== full.Size) {
    throw new Error('缺少本次构建的 Windows 全量基线');
}
if (baseVersion && (!delta || !safeName.test(delta.FileName) || delta.Size >= full.Size)) {
    throw new Error(`未生成从 ${baseVersion} 到 ${version} 的 Windows 增量包`);
}
await mkdir(destination, { recursive: true });
const feedName = 'releases.win.json';
await writeFile(path.join(destination, feedName), JSON.stringify({ Assets: baseVersion ? [full, delta] : [full] }));
const names = [feedName];
if (baseVersion) {
    const deltaFile = path.join(bundles, delta.FileName);
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(deltaFile)) hash.update(chunk);
    if ((await stat(deltaFile)).size !== delta.Size || hash.digest('hex').toLowerCase() !== delta.SHA256.toLowerCase()) {
        throw new Error('Velopack 增量包校验失败');
    }
    await copyFile(deltaFile, path.join(destination, delta.FileName));
    names.push(delta.FileName);
}
const files = [];
for (const name of names) {
    const file = path.join(destination, name);
    const hash = createHash('sha512');
    for await (const chunk of createReadStream(file)) hash.update(chunk);
    files.push({ name, size: (await stat(file)).size, sha512: hash.digest('base64') });
}
await writeFile(path.join(destination, 'release.json'), JSON.stringify({ version, ...(baseVersion ? { baseVersion } : {}), files }));
