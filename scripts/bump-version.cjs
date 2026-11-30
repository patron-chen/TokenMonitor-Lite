'use strict';

const { spawnSync } = require('node:child_process');
const { readFileSync, writeFileSync } = require('node:fs');
const { join, resolve } = require('node:path');
const readline = require('node:readline/promises');

const root = resolve(__dirname, '..');
const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+([0-9A-Za-z.-]+))?$/;

// Ensure written text files always use CRLF on Windows.
function toCrlf(text)
{
  return text.replace(/\r?\n/g, '\r\n');
}

function readText(relativePath)
{
  return readFileSync(join(root, relativePath), 'utf8');
}

function writeText(relativePath, content)
{
  writeFileSync(join(root, relativePath), toCrlf(content), 'utf8');
}

function parseSemver(input)
{
  const normalized = String(input || '').trim().replace(/^v/i, '');
  const match = normalized.match(SEMVER_RE);
  if (!match) return null;
  const [, major, minor, patch, pre, build] = match;
  // Reject leading zeros on numeric identifiers per semver.
  for (const part of [major, minor, patch])
  {
    if (part.length > 1 && part.startsWith('0')) return null;
  }
  return {
    raw: normalized,
    major: Number(major),
    minor: Number(minor),
    patch: Number(patch),
    pre: pre || '',
    build: build || ''
  };
}

function computeNextVersion(currentVersion, spec)
{
  const current = parseSemver(currentVersion);
  if (!current)
  {
    throw new Error(`Current package.json version is not valid semver: ${currentVersion}`);
  }

  const trimmed = String(spec || '').trim();
  if (!trimmed || trimmed === 'patch')
  {
    return `${current.major}.${current.minor}.${current.patch + 1}`;
  }
  if (trimmed === 'minor')
  {
    return `${current.major}.${current.minor + 1}.0`;
  }
  if (trimmed === 'major')
  {
    return `${current.major + 1}.0.0`;
  }

  const parsed = parseSemver(trimmed);
  if (!parsed)
  {
    throw new Error(`Invalid target version "${spec}". Use patch, minor, major, or x.y.z.`);
  }
  return parsed.raw;
}

function readPackageVersion(cargoToml)
{
  const match = cargoToml.match(/\[package\](?:(?!^\[)[\s\S])*?^version\s*=\s*"([^"]+)"/m);
  if (!match) throw new Error('Could not find [package] version in src-tauri/Cargo.toml.');
  return match[1];
}

function readCargoLockVersion(cargoLock)
{
  const match = cargoLock.match(/\[\[package\]\]\r?\nname = "token-monitor-lite"\r?\nversion = "([^"]+)"/);
  if (!match) throw new Error('Could not find token-monitor-lite version in src-tauri/Cargo.lock.');
  return match[1];
}

function inspectCurrentVersions()
{
  const packageJson = JSON.parse(readText('package.json'));
  const packageLock = JSON.parse(readText('package-lock.json'));
  const tauriConf = JSON.parse(readText('src-tauri/tauri.conf.json'));
  const cargoToml = readText('src-tauri/Cargo.toml');
  const cargoLock = readText('src-tauri/Cargo.lock');

  const versions = {
    'package.json': packageJson.version,
    'package-lock.json': packageLock.version,
    'package-lock.json packages[""]': packageLock.packages?.['']?.version,
    'src-tauri/tauri.conf.json': tauriConf.version,
    'src-tauri/Cargo.toml': readPackageVersion(cargoToml),
    'src-tauri/Cargo.lock': readCargoLockVersion(cargoLock)
  };
  return versions;
}

function assertConsistentVersions(versions, force)
{
  const base = versions['package.json'];
  const mismatched = Object.entries(versions).filter(([, value]) => value !== base);
  if (mismatched.length > 0 && !force)
  {
    const details = mismatched.map(([file, value]) => `  - ${file}: ${value ?? '<missing>'}`).join('\n');
    throw new Error(
      `Version mismatch detected (package.json is ${base}):\n${details}\nPass --force to override.`
    );
  }
  return base;
}

function replaceOnce(text, pattern, replacer, label)
{
  let count = 0;
  const updated = text.replace(pattern, (...args) => {
    count += 1;
    return replacer(...args);
  });
  if (count !== 1)
  {
    throw new Error(`Expected 1 match for ${label}, found ${count}.`);
  }
  return updated;
}

function updatePackageJson(text, nextVersion)
{
  const updated = replaceOnce(
    text,
    /^(\s*"version"\s*:\s*)"[^"]+"/m,
    (_match, prefix) => `${prefix}"${nextVersion}"`,
    'package.json version'
  );
  if (JSON.parse(updated).version !== nextVersion)
  {
    throw new Error('Failed to verify updated package.json.');
  }
  return updated;
}

function updatePackageLock(text, nextVersion)
{
  // Update top-level version and the root "" package entry while preserving formatting.
  let updated = replaceOnce(
    text,
    /^(\{\r?\n\s*"name"\s*:\s*"token-monitor-lite",\r?\n\s*"version"\s*:\s*)"[^"]+"/m,
    (_match, prefix) => `${prefix}"${nextVersion}"`,
    'package-lock.json top-level version'
  );
  updated = replaceOnce(
    updated,
    /("packages"\s*:\s*\{\r?\n\s*""\s*:\s*\{\r?\n\s*"name"\s*:\s*"token-monitor-lite",\r?\n\s*"version"\s*:\s*)"[^"]+"/,
    (_match, prefix) => `${prefix}"${nextVersion}"`,
    'package-lock.json root package version'
  );
  const parsed = JSON.parse(updated);
  if (parsed.version !== nextVersion || parsed.packages?.['']?.version !== nextVersion)
  {
    throw new Error('Failed to verify updated package-lock.json.');
  }
  return updated;
}

function updateTauriConf(text, nextVersion)
{
  const updated = replaceOnce(
    text,
    /^(\s*"version"\s*:\s*)"[^"]+"/m,
    (_match, prefix) => `${prefix}"${nextVersion}"`,
    'src-tauri/tauri.conf.json version'
  );
  if (JSON.parse(updated).version !== nextVersion)
  {
    throw new Error('Failed to verify updated src-tauri/tauri.conf.json.');
  }
  return updated;
}

function updateCargoToml(text, nextVersion)
{
  const updated = replaceOnce(
    text,
    /(\[package\](?:(?!^\[)[\s\S])*?^version\s*=\s*)"[^"]+"/m,
    (_match, prefix) => `${prefix}"${nextVersion}"`,
    'src-tauri/Cargo.toml [package] version'
  );
  if (readPackageVersion(updated) !== nextVersion)
  {
    throw new Error('Failed to verify updated src-tauri/Cargo.toml.');
  }
  return updated;
}

function updateCargoLock(text, nextVersion)
{
  const updated = replaceOnce(
    text,
    /(\[\[package\]\]\r?\nname = "token-monitor-lite"\r?\nversion = )"[^"]+"/,
    (_match, prefix) => `${prefix}"${nextVersion}"`,
    'src-tauri/Cargo.lock token-monitor-lite version'
  );
  if (readCargoLockVersion(updated) !== nextVersion)
  {
    throw new Error('Failed to verify updated src-tauri/Cargo.lock.');
  }
  return updated;
}

function updateReadme(text, nextVersion)
{
  let updated = replaceOnce(
    text,
    /^git tag -a v\S+ -m "Token Monitor Lite [^"]+"/m,
    () => `git tag -a v${nextVersion} -m "Token Monitor Lite ${nextVersion}"`,
    'README.md git tag command'
  );
  updated = replaceOnce(
    updated,
    /^git push origin v\S+/m,
    () => `git push origin v${nextVersion}`,
    'README.md git push tag command'
  );
  return updated;
}

function verifyCargoLocked(nextVersion)
{
  const result = spawnSync(
    'cargo.exe',
    ['metadata', '--locked', '--no-deps', '--format-version', '1', '--manifest-path', 'src-tauri/Cargo.toml'],
    { cwd: root, encoding: 'utf8' }
  );
  if (result.error && result.error.code === 'ENOENT')
  {
    console.log('[WARN] cargo.exe not found; skipped cargo metadata --locked check.');
    return;
  }
  if (result.error) throw result.error;
  if (result.status !== 0)
  {
    throw new Error(`cargo metadata --locked failed:\n${result.stderr || result.stdout}`);
  }
  const metadata = JSON.parse(result.stdout);
  const rustVersion = metadata.packages?.[0]?.version;
  if (rustVersion !== nextVersion)
  {
    throw new Error(`cargo metadata reported ${rustVersion}, expected ${nextVersion}.`);
  }
}

function parseCliArgs(argv)
{
  let target = null;
  let dryRun = false;
  let force = false;
  let interactive = false;
  let help = false;

  for (const arg of argv)
  {
    if (arg === '--dry-run') dryRun = true;
    else if (arg === '--force') force = true;
    else if (arg === '--interactive') interactive = true;
    else if (arg === '-h' || arg === '--help') help = true;
    else if (arg.startsWith('-')) throw new Error(`Unknown option: ${arg}`);
    else if (!target) target = arg;
    else throw new Error(`Unexpected extra argument: ${arg}`);
  }

  return { target, dryRun, force, interactive, help };
}

function printUsage()
{
  console.log('Usage: bump-version.bat [patch | minor | major | <version>] [--dry-run] [--force]');
  console.log('Examples:');
  console.log('  bump-version.bat           Interactive prompt (Enter = next patch)');
  console.log('  bump-version.bat patch     Bump patch version (x.y.z -> x.y.(z+1))');
  console.log('  bump-version.bat minor     Bump minor version (x.y.z -> x.(y+1).0)');
  console.log('  bump-version.bat major     Bump major version (x.y.z -> (x+1).0.0)');
  console.log('  bump-version.bat 0.2.0     Set explicit version 0.2.0');
}

async function promptTarget(currentVersion)
{
  const nextPatch = computeNextVersion(currentVersion, 'patch');
  const nextMinor = computeNextVersion(currentVersion, 'minor');
  console.log(`Current version: ${currentVersion}`);
  console.log(`Suggestions    : patch=${nextPatch}, minor=${nextMinor}`);

  const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
  try
  {
    const answer = await rl.question(
      `Enter target version (Press Enter for ${nextPatch}, or patch/minor/major/x.y.z, q to cancel): `
    );
    const trimmed = answer.trim();
    if (/^(q|quit|exit)$/i.test(trimmed)) return null;
    return trimmed || 'patch';
  }
  finally
  {
    rl.close();
  }
}

async function main()
{
  const args = parseCliArgs(process.argv.slice(2));
  if (args.help)
  {
    printUsage();
    return;
  }

  const versions = inspectCurrentVersions();
  const currentVersion = assertConsistentVersions(versions, args.force);

  let spec = args.target;
  if (!spec && args.interactive)
  {
    spec = await promptTarget(currentVersion);
    if (!spec)
    {
      console.log('Cancelled.');
      return;
    }
  }
  if (!spec) spec = 'patch';

  const nextVersion = computeNextVersion(currentVersion, spec);
  if (nextVersion === currentVersion)
  {
    throw new Error(`Target version is already ${currentVersion}.`);
  }

  const updates = [
    ['package.json', updatePackageJson],
    ['package-lock.json', updatePackageLock],
    ['src-tauri/Cargo.toml', updateCargoToml],
    ['src-tauri/Cargo.lock', updateCargoLock],
    ['src-tauri/tauri.conf.json', updateTauriConf],
    ['README.md', updateReadme]
  ];

  const prepared = updates.map(([file, transform]) => [file, transform(readText(file), nextVersion)]);

  if (args.dryRun)
  {
    console.log(`[DRY-RUN] ${currentVersion} -> ${nextVersion}`);
    for (const [file] of prepared) console.log(`  would update ${file}`);
    return;
  }

  for (const [file, content] of prepared)
  {
    writeText(file, content);
  }

  verifyCargoLocked(nextVersion);

  console.log(`[OK] Version bumped: ${currentVersion} -> ${nextVersion}`);
  for (const [file] of prepared) console.log(`  updated ${file}`);
  console.log('');
  console.log('Next steps:');
  console.log(`  git diff`);
  console.log(`  git commit -am "chore(release): bump version to ${nextVersion}"`);
  console.log(`  git tag -a v${nextVersion} -m "Token Monitor Lite ${nextVersion}"`);
}

main().catch((error) => {
  console.error(`[ERROR] ${error.message}`);
  process.exitCode = 1;
});
