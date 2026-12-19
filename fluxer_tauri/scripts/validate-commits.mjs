#!/usr/bin/env node
// SPDX-License-Identifier: AGPL-3.0-or-later
// Validates commit messages and PR titles against Fluxer Tauri Conventional Commits rules.

import {execFileSync} from 'node:child_process';
import fs from 'node:fs';

export const ALLOWED_TYPES = [
	'feat',
	'fix',
	'perf',
	'refactor',
	'docs',
	'style',
	'test',
	'build',
	'ci',
	'chore',
];

const HEADER_REGEX = new RegExp(
	`^(revert: )?(${ALLOWED_TYPES.join('|')})(\\([a-z0-9._/-]+\\))?!?: \\S.{1,98}$`,
);

const MERGE_COMMIT_REGEX = /^Merge (pull request|branch|remote-tracking branch|tag) /;

export function validateCommitMessage(rawMessage) {
	if (typeof rawMessage !== 'string') {
		return {valid: false, reason: 'Commit message is empty'};
	}
	const lines = rawMessage
		.replace(/\r\n/g, '\n')
		.split('\n')
		.filter((line) => !line.startsWith('#'));
	const header = (lines[0] ?? '').trim();
	if (!header) {
		return {valid: false, reason: 'Commit subject line is empty'};
	}
	if (MERGE_COMMIT_REGEX.test(header)) {
		return {valid: true, header, isMerge: true};
	}
	if (header.length > 100) {
		return {
			valid: false,
			header,
			reason: `Subject line exceeds 100 characters (${header.length})`,
		};
	}
	if (!HEADER_REGEX.test(header)) {
		return {
			valid: false,
			header,
			reason:
				'Subject must match `<type>[optional (scope)][!]: <description>` (e.g. `feat(tauri): add portable updater`)',
		};
	}
	return {valid: true, header, isMerge: false};
}

function formatGuidance() {
	return [
		'',
		'Формат сообщения коммита / Commit message format:',
		'  <type>(<scope>): <краткое описание / short summary>',
		'  <type>(<scope>)!: <необратимое изменение / breaking change>',
		'',
		`Допустимые типы / Allowed types: ${ALLOWED_TYPES.join(', ')}`,
		'Влияние на автоверсионирование / Auto-versioning rules:',
		'  - feat(...): ...          -> MINOR (0.X.0)',
		'  - fix(...): / perf(...):  -> PATCH (0.0.X)',
		'  - <type>(...)!: ...       -> MAJOR (X.0.0) (или BREAKING CHANGE: в теле коммита)',
		'',
		'Примеры / Examples:',
		'  feat(tauri): add portable single-exe build and dev update channel',
		'  fix(ci): exclude linuxdeploy helper binaries from release assets',
		'  feat(updater)!: migrate update manifest format',
		'',
	].join('\n');
}

function getCommitsInRange(range, firstParent = false) {
	const args = ['log'];
	if (firstParent) {
		args.push('--first-parent');
	}
	args.push('--format=%H%x1f%B%x1e', range);
	const out = execFileSync('git', args, {
		encoding: 'utf8',
	});
	return out
		.split('\x1e')
		.map((entry) => entry.trim())
		.filter(Boolean)
		.map((entry) => {
			const sep = entry.indexOf('\x1f');
			return {
				sha: entry.slice(0, sep).trim(),
				message: entry.slice(sep + 1).trim(),
			};
		});
}

function main() {
	const args = process.argv.slice(2);
	let msgFile = null;
	let range = null;
	let title = null;
	let firstParent = false;

	for (let i = 0; i < args.length; i++) {
		if (args[i] === '--msg-file' && args[i + 1]) {
			msgFile = args[++i];
		} else if (args[i] === '--range' && args[i + 1]) {
			range = args[++i];
		} else if (args[i] === '--title' && args[i + 1] !== undefined) {
			title = args[++i];
		} else if (args[i] === '--first-parent') {
			firstParent = true;
		} else if (!args[i].startsWith('--') && !msgFile) {
			msgFile = args[i];
		}
	}

	const failures = [];

	if (title !== null) {
		const res = validateCommitMessage(title);
		if (!res.valid) {
			failures.push({label: `PR Title "${title}"`, reason: res.reason});
		}
	}

	if (msgFile) {
		const content = fs.readFileSync(msgFile, 'utf8');
		const res = validateCommitMessage(content);
		if (!res.valid) {
			failures.push({label: `Commit "${res.header ?? ''}"`, reason: res.reason});
		}
	}

	if (range) {
		const commits = getCommitsInRange(range, firstParent);
		for (const c of commits) {
			const res = validateCommitMessage(c.message);
			if (!res.valid) {
				failures.push({
					label: `${c.sha.slice(0, 9)} "${res.header ?? ''}"`,
					reason: res.reason,
				});
			}
		}
		if (commits.length > 0 && failures.length === 0) {
			console.log(`Validated ${commits.length} commit(s) in range ${range}: OK`);
		}
	}

	if (!msgFile && !range && title === null) {
		const headMsg = execFileSync('git', ['log', '-1', '--format=%B'], {encoding: 'utf8'});
		const res = validateCommitMessage(headMsg);
		if (!res.valid) {
			failures.push({label: `HEAD "${res.header ?? ''}"`, reason: res.reason});
		} else {
			console.log(`Validated HEAD commit "${res.header}": OK`);
		}
	}

	if (failures.length > 0) {
		console.error('Ошибка проверки сообщений коммитов / Commit message validation failed:');
		for (const f of failures) {
			console.error(`  ✗ ${f.label}\n    -> ${f.reason}`);
		}
		console.error(formatGuidance());
		process.exit(1);
	}
}

if (import.meta.url === `file://${process.argv[1]?.replace(/\\/g, '/')}` || process.argv[1]?.endsWith('validate-commits.mjs')) {
	main();
}
