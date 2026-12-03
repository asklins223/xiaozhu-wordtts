import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { copyFile, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';

const [staging, installers] = process.argv.slice(2);
if (!staging || !installers) throw new Error('缺少暂存目录或安装包目录');

const sources = [
    ['macos', 'XiaozhuWordTTS-osx-Setup.dmg'],
    ['windows', 'XiaozhuWordTTS-win-Setup.exe'],
    ['linux', 'XiaozhuWordTTS.AppImage'],
];
const manifestPath = path.join(staging, 'release.json');
const manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
const names = new Set(manifest.files.map(file => file.name));
for (const [platform, name] of sources) {
    const source = path.join(installers, platform, name);
    const size = (await stat(source)).size;
    if (!Number.isSafeInteger(size) || size <= 0) throw new Error(`安装包为空：${name}`);
    if (names.has(name)) throw new Error(`发布清单已有同名文件：${name}`);
    const hash = createHash('sha512');
    for await (const chunk of createReadStream(source)) hash.update(chunk);
    await copyFile(source, path.join(staging, name));
    manifest.files.push({ name, size, sha512: hash.digest('base64') });
    names.add(name);
}
await writeFile(manifestPath, JSON.stringify(manifest));
