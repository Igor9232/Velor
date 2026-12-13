// Run npm ci, then npm run render. Requires FFmpeg on PATH.
import {execFileSync} from 'node:child_process';
import {copyFileSync, cpSync, mkdirSync} from 'node:fs';
import {dirname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(here, '../../site/assets');
const out = join(here, 'out');
const assets = join(out, 'assets');
mkdirSync(assets, {recursive: true});
for (const name of ['screens', 'plates', 'fonts', 'logo.png', 'silk.svg']) {
  cpSync(join(site, name), join(assets, name), {recursive: true});
}
copyFileSync(join(here, 'unmarked.webp'), join(assets, 'unmarked.webp'));

const cli = join(here, 'node_modules/@remotion/cli/remotion-cli.js');
const run = (binary, args) => execFileSync(binary, args, {cwd: here, stdio: 'inherit'});
const master = join(out, 'velor.mp4');
const options = ['--public-dir=' + assets];
if (process.env.CHROME_PATH) options.push('--browser-executable=' + process.env.CHROME_PATH);

run(process.execPath, [cli, 'render', 'index.tsx', 'Velor', master,
  '--codec=h264', '--crf=21', '--x264-preset=slow', '--concurrency=5', '--pixel-format=yuv420p', '--muted', ...options]);

const encode = args => run('ffmpeg', ['-y', '-loglevel', 'error', '-i', master, ...args]);
encode(['-an', '-c:v', 'copy', '-movflags', '+faststart', join(site, 'demo.mp4')]);
encode(['-ss', '2.800', '-frames:v', '1', '-q:v', '2', join(site, 'demo-poster.jpg')]);
