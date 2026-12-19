#!/usr/bin/env node
// SPDX-License-Identifier: AGPL-3.0-or-later
// Configures local Git hooks (.githooks/commit-msg) for commit message validation.

import {execFileSync} from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '..', '..');
const hookFile = path.join(repoRoot, '.githooks', 'commit-msg');

try {
	if (fs.existsSync(path.join(repoRoot, '.git')) && fs.existsSync(hookFile)) {
		try {
			fs.chmodSync(hookFile, 0o755);
		} catch {
			// Windows chmod no-op
		}
		execFileSync('git', ['config', 'core.hooksPath', '.githooks'], {
			cwd: repoRoot,
			stdio: 'ignore',
		});
		execFileSync('git', ['config', 'merge.ours.driver', 'true'], {
			cwd: repoRoot,
			stdio: 'ignore',
		});
	}
} catch {
	// Ignore in CI or non-git environments
}
