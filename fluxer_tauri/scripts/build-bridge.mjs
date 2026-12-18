// SPDX-License-Identifier: AGPL-3.0-or-later

import * as fs from 'node:fs';
import * as path from 'node:path';
import * as esbuild from 'esbuild';

const rootDir = path.resolve(import.meta.dirname, '..');
const entry = path.join(rootDir, 'bridge', 'index.ts');
const outFile = path.join(rootDir, 'dist', 'bridge.js');

fs.mkdirSync(path.dirname(outFile), {recursive: true});

await esbuild.build({
	entryPoints: [entry],
	bundle: true,
	format: 'iife',
	platform: 'browser',
	target: ['chrome111', 'safari16'],
	minify: true,
	outfile: outFile,
});

console.log(`Built Tauri bridge -> ${outFile}`);
