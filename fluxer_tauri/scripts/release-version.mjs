#!/usr/bin/env node
// SPDX-License-Identifier: AGPL-3.0-or-later
// Computes next SemVer version (major/minor/patch + optional -dev.N prerelease)
// from Conventional Commits, generates Markdown changelog, and optionally updates Tauri manifests.

import {execFileSync} from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const TAURI_ROOT = path.resolve(__dirname, '..');
const REPO_ROOT = path.resolve(TAURI_ROOT, '..');

const STABLE_TAG_RE = /^tauri-v(\d+)\.(\d+)\.(\d+)$/;
const DEV_TAG_RE = /^tauri-v(\d+)\.(\d+)\.(\d+)-dev\.(\d+)$/;
const CONVENTIONAL_RE = /^(revert: )?([a-z]+)(?:\(([^)]+)\))?(!)?:\s*(.+)$/;

export function parseSemverCore(str) {
	const clean = String(str).trim().replace(/^(tauri-v|v)/, '').split('-')[0];
	const parts = clean.split('.').map((n) => Number.parseInt(n, 10));
	if (parts.length !== 3 || parts.some((n) => Number.isNaN(n) || n < 0)) {
		throw new Error(`Invalid core semver: ${str}`);
	}
	return {major: parts[0], minor: parts[1], patch: parts[2]};
}

export function compareCore(a, b) {
	if (a.major !== b.major) return a.major - b.major;
	if (a.minor !== b.minor) return a.minor - b.minor;
	return a.patch - b.patch;
}

export function parseCommit(sha, rawMessage) {
	const lines = rawMessage.replace(/\r\n/g, '\n').trim().split('\n');
	const header = (lines[0] ?? '').trim();
	const body = lines.slice(1).join('\n').trim();
	const m = CONVENTIONAL_RE.exec(header);
	const hasBreakingFooter = /^BREAKING[ -]CHANGE:\s+/m.test(body);

	if (!m) {
		return {
			sha,
			header,
			type: 'other',
			scope: null,
			description: header,
			breaking: hasBreakingFooter,
			isMerge: /^Merge /.test(header),
		};
	}
	return {
		sha,
		header,
		type: m[2],
		scope: m[3] ?? null,
		description: m[5].trim(),
		breaking: Boolean(m[4]) || hasBreakingFooter,
		isMerge: false,
	};
}

export function determineBump(commits) {
	let bump = 'patch';
	for (const c of commits) {
		if (c.isMerge) continue;
		if (c.breaking) {
			return 'major';
		}
		if (c.type === 'feat') {
			bump = 'minor';
		}
	}
	return bump;
}

export function applyBump(core, bump) {
	if (bump === 'major') {
		return {major: core.major + 1, minor: 0, patch: 0};
	}
	if (bump === 'minor') {
		return {major: core.major, minor: core.minor + 1, patch: 0};
	}
	return {major: core.major, minor: core.minor, patch: core.patch + 1};
}

const MAX_UPSTREAM_LINES = 60;

export function generateChangelogMarkdown({
	version,
	channel,
	baseTag,
	commits,
	upstreamCommits = [],
	repo,
}) {
	const nonMerge = commits.filter((c) => !c.isMerge);
	const breaking = [];
	const features = [];
	const fixes = [];
	const perfRefactor = [];
	const chores = [];

	for (const c of nonMerge) {
		const shortSha = c.sha.slice(0, 7);
		const shaLink = repo ? `[${shortSha}](https://github.com/${repo}/commit/${c.sha})` : shortSha;
		const scopePrefix = c.scope ? `**${c.scope}:** ` : '';
		const line = `- ${scopePrefix}${c.description} (${shaLink})`;

		if (c.breaking) {
			breaking.push(line);
		}
		if (c.type === 'feat') {
			features.push(line);
		} else if (c.type === 'fix') {
			fixes.push(line);
		} else if (c.type === 'perf' || c.type === 'refactor') {
			perfRefactor.push(line);
		} else {
			chores.push(line);
		}
	}

	const sections = [];
	const titleSuffix = channel === 'dev' ? ' (Тестовая сборка / Dev Prerelease)' : '';
	sections.push(`## Fluxer Tauri v${version}${titleSuffix}`);
	sections.push('');

	if (breaking.length > 0) {
		sections.push('### ⚠️ Необратимые изменения / Breaking Changes');
		sections.push(...breaking, '');
	}
	if (features.length > 0) {
		sections.push('### ✨ Новый функционал / Features');
		sections.push(...features, '');
	}
	if (fixes.length > 0) {
		sections.push('### 🐛 Исправления / Bug Fixes');
		sections.push(...fixes, '');
	}
	if (perfRefactor.length > 0) {
		sections.push('### ⚡ Производительность и рефакторинг / Performance & Refactoring');
		sections.push(...perfRefactor, '');
	}
	if (chores.length > 0) {
		sections.push('### 🔧 Сборка, CI и обслуживание / Build & Chores');
		sections.push(...chores, '');
	}
	if (nonMerge.length === 0 && upstreamCommits.length === 0) {
		sections.push('- Технический выпуск без функциональных изменений / Maintenance build.', '');
	}
	if (upstreamCommits.length > 0) {
		const upLines = upstreamCommits.slice(0, MAX_UPSTREAM_LINES).map((c) => {
			const shortSha = c.sha.slice(0, 7);
			const shaLink = repo ? `[${shortSha}](https://github.com/${repo}/commit/${c.sha})` : shortSha;
			const scopePrefix = c.scope ? `**${c.scope}:** ` : '';
			return `- ${scopePrefix}${c.description} (${shaLink})`;
		});
		if (upstreamCommits.length > MAX_UPSTREAM_LINES) {
			upLines.push(
				`- ...и ещё ${upstreamCommits.length - MAX_UPSTREAM_LINES} коммит(ов) (см. полный список изменений ниже).`,
			);
		}
		sections.push('### 🔄 Обновления из основного проекта (upstream)');
		if (upstreamCommits.length > 15) {
			sections.push(
				`<details>`,
				`<summary>Показать коммиты из upstream (${upstreamCommits.length})</summary>`,
				'',
				...upLines,
				'',
				`</details>`,
				'',
			);
		} else {
			sections.push(...upLines, '');
		}
	}
	if (baseTag && repo) {
		sections.push(`**Полный список изменений / Full Changelog**: https://github.com/${repo}/compare/${baseTag}...tauri-v${version}`);
	}
	return sections.join('\n').trim() + '\n';
}

function gitLines(args) {
	return execFileSync('git', args, {cwd: REPO_ROOT, encoding: 'utf8'})
		.split(/\r?\n/)
		.map((s) => s.trim())
		.filter(Boolean);
}

function getAllTags() {
	return gitLines(['tag', '-l', 'tauri-v*']);
}

function findLatestStableBase(tags) {
	let best = null;
	for (const t of tags) {
		const m = STABLE_TAG_RE.exec(t);
		if (!m) continue;
		const core = {
			major: Number.parseInt(m[1], 10),
			minor: Number.parseInt(m[2], 10),
			patch: Number.parseInt(m[3], 10),
		};
		if (!best || compareCore(core, best.core) > 0) {
			best = {tag: t, core};
		}
	}
	return best;
}

function findLatestDevTagForCore(tags, targetCore) {
	let bestNum = 0;
	let bestTag = null;
	for (const t of tags) {
		const m = DEV_TAG_RE.exec(t);
		if (!m) continue;
		const core = {
			major: Number.parseInt(m[1], 10),
			minor: Number.parseInt(m[2], 10),
			patch: Number.parseInt(m[3], 10),
		};
		const num = Number.parseInt(m[4], 10);
		if (compareCore(core, targetCore) === 0 && num > bestNum) {
			bestNum = num;
			bestTag = t;
		}
	}
	return {bestNum, bestTag};
}

function isAncestor(ref) {
	try {
		execFileSync('git', ['merge-base', '--is-ancestor', ref, 'HEAD'], {
			cwd: REPO_ROOT,
			stdio: 'ignore',
		});
		return true;
	} catch {
		return false;
	}
}

const TRACKED_PATHS = [
	'fluxer_tauri',
	'.github/workflows/release-tauri.yaml',
	'.github/workflows/validate-commits.yaml',
	'.github/workflows/sync-upstream.yaml',
	'AGENTS.md',
];

function readCommitsSince(baseTag) {
	const rangeArgs =
		baseTag && isAncestor(baseTag)
			? ['log', '--format=%H%x1f%B%x1e', `${baseTag}..HEAD`, '--', ...TRACKED_PATHS]
			: ['log', '--format=%H%x1f%B%x1e', '-n', '50', 'HEAD', '--', ...TRACKED_PATHS];

	const out = execFileSync('git', rangeArgs, {cwd: REPO_ROOT, encoding: 'utf8'});
	return out
		.split('\x1e')
		.map((s) => s.trim())
		.filter(Boolean)
		.map((entry) => {
			const sep = entry.indexOf('\x1f');
			return parseCommit(entry.slice(0, sep).trim(), entry.slice(sep + 1).trim());
		})
		.filter((c) => !c.header.startsWith('chore(sync):'));
}

function readUpstreamCommitsSince(baseTag, ourShaSet) {
	if (!baseTag || !isAncestor(baseTag)) {
		return [];
	}
	const rangeArgs = [
		'log',
		'--no-merges',
		'--format=%H%x1f%B%x1e',
		`${baseTag}..HEAD`,
		'--',
		'.',
		':!fluxer_tauri',
		':!.github',
		':!AGENTS.md',
		':!CLAUDE.md',
		':!README.md',
	];
	const out = execFileSync('git', rangeArgs, {cwd: REPO_ROOT, encoding: 'utf8'});
	return out
		.split('\x1e')
		.map((s) => s.trim())
		.filter(Boolean)
		.map((entry) => {
			const sep = entry.indexOf('\x1f');
			return parseCommit(entry.slice(0, sep).trim(), entry.slice(sep + 1).trim());
		})
		.filter((c) => !ourShaSet.has(c.sha) && !c.header.startsWith('chore(sync):'));
}

function applyVersionToManifests(version, channel) {
	const pkgPath = path.join(TAURI_ROOT, 'package.json');
	const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
	pkg.version = version;
	fs.writeFileSync(pkgPath, JSON.stringify(pkg, null, 2) + '\n');

	const confPath = path.join(TAURI_ROOT, 'src-tauri', 'tauri.conf.json');
	const conf = JSON.parse(fs.readFileSync(confPath, 'utf8'));
	conf.version = version;
	// WiX (.msi) on Windows rejects SemVer pre-release identifiers like "-dev.N";
	// build NSIS + Portable .exe + Linux packages for dev prereleases, and full "all" (incl. MSI) for stable releases.
	if (channel === 'dev' || version.includes('-')) {
		conf.bundle = conf.bundle ?? {};
		conf.bundle.targets = ['nsis', 'deb', 'rpm', 'appimage'];
	}
	fs.writeFileSync(confPath, JSON.stringify(conf, null, 2) + '\n');

	const cargoPath = path.join(TAURI_ROOT, 'src-tauri', 'Cargo.toml');
	const cargo = fs
		.readFileSync(cargoPath, 'utf8')
		.replace(/^version = ".*"$/m, `version = "${version}"`);
	fs.writeFileSync(cargoPath, cargo);
}

function main() {
	const args = process.argv.slice(2);
	let channel = 'release';
	let explicitVersion = '';
	let buildNumber = null;
	let changelogOut = null;
	let githubOutput = null;
	let apply = false;
	let repo = process.env.GITHUB_REPOSITORY || 'ToliBam/Fluxer';

	for (let i = 0; i < args.length; i++) {
		const a = args[i];
		if (a === '--channel' && args[i + 1]) channel = args[++i];
		else if (a === '--version' && args[i + 1]) explicitVersion = args[++i];
		else if (a === '--build-number' && args[i + 1]) buildNumber = Number.parseInt(args[++i], 10);
		else if (a === '--changelog-out' && args[i + 1]) changelogOut = args[++i];
		else if (a === '--github-output' && args[i + 1]) githubOutput = args[++i];
		else if (a === '--repo' && args[i + 1]) repo = args[++i];
		else if (a === '--apply') apply = true;
	}

	if (channel !== 'release' && channel !== 'dev') {
		throw new Error(`Invalid --channel "${channel}" (expected "release" or "dev")`);
	}

	const tags = getAllTags();
	const latestStable = findLatestStableBase(tags);
	const confVersion = JSON.parse(
		fs.readFileSync(path.join(TAURI_ROOT, 'src-tauri', 'tauri.conf.json'), 'utf8'),
	).version;
	const baseCore = latestStable ? latestStable.core : parseSemverCore(confVersion);
	const baseStableTag = latestStable ? latestStable.tag : null;

	const commitsSinceStable = readCommitsSince(baseStableTag);
	const bump = determineBump(commitsSinceStable);
	const nextCore = applyBump(baseCore, bump);
	const coreStr = `${nextCore.major}.${nextCore.minor}.${nextCore.patch}`;

	let version;
	let changelogBaseTag = baseStableTag;
	let changelogCommits = commitsSinceStable;

	if (explicitVersion) {
		version = explicitVersion.replace(/^(tauri-v|v)/, '');
	} else if (channel === 'dev') {
		const {bestNum, bestTag} = findLatestDevTagForCore(tags, nextCore);
		const nextDevNum =
			buildNumber && !Number.isNaN(buildNumber) ? Math.max(bestNum + 1, buildNumber) : bestNum + 1;
		version = `${coreStr}-dev.${nextDevNum}`;
		if (bestTag && isAncestor(bestTag)) {
			const sinceLastDev = readCommitsSince(bestTag);
			if (sinceLastDev.length > 0) {
				changelogBaseTag = bestTag;
				changelogCommits = sinceLastDev;
			}
		}
	} else {
		version = coreStr;
	}

	const tag = `tauri-v${version}`;
	const prerelease = channel === 'dev' || version.includes('-');
	const ourShaSet = new Set(changelogCommits.map((c) => c.sha));
	const upstreamCommits = readUpstreamCommitsSince(changelogBaseTag, ourShaSet);
	const changelog = generateChangelogMarkdown({
		version,
		channel,
		baseTag: changelogBaseTag,
		commits: changelogCommits,
		upstreamCommits,
		repo,
	});

	if (changelogOut) {
		fs.writeFileSync(path.resolve(REPO_ROOT, changelogOut), changelog, 'utf8');
	}
	if (apply) {
		applyVersionToManifests(version, channel);
	}
	if (githubOutput) {
		const lines = [
			`version=${version}`,
			`tag=${tag}`,
			`prerelease=${prerelease ? 'true' : 'false'}`,
			`channel=${channel}`,
			`bump=${bump}`,
		];
		fs.appendFileSync(githubOutput, lines.join('\n') + '\n', 'utf8');
	}

	console.log(
		JSON.stringify(
			{
				channel,
				baseTag: baseStableTag,
				bump,
				version,
				tag,
				prerelease,
				commitsAnalyzed: changelogCommits.length,
				upstreamCommitsIncluded: upstreamCommits.length,
			},
			null,
			2,
		),
	);
}

if (import.meta.url === `file://${process.argv[1]?.replace(/\\/g, '/')}` || process.argv[1]?.endsWith('release-version.mjs')) {
	main();
}
