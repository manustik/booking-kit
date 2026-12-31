#!/usr/bin/env node
// Generates a CycloneDX 1.5 JSON SBOM for the `bookingd` binary from `cargo metadata`.
//
// Zero dependencies (Node 20+ built-ins only) and deterministic: the component list is the
// package graph reachable from `booking-http` through normal + build dependencies for the target
// platform (dev-dependencies are excluded), sorted by name and version.
//
// Usage:
//   node scripts/sbom.mjs --target x86_64-unknown-linux-gnu --version 1.4.0 \
//     --output bookingd-v1.4.0-x86_64-unknown-linux-gnu.cdx.json
//   node scripts/sbom.mjs --target x86_64-pc-windows-msvc --output bookingd.cdx.json

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const TOOL_NAME = 'booking-kit-sbom';
const TOOL_VERSION = '1.0.0';

function usage(exitCode) {
  const stream = exitCode === 0 ? process.stdout : process.stderr;
  stream.write(
    [
      'usage: node scripts/sbom.mjs --target <triple> [--version <version>] [--output <file>]',
      '',
      '  --target <triple>   Rust target triple used to filter platform-specific dependencies',
      '                      (default: no platform filter, includes all targets)',
      '  --version <version> Version recorded for the bookingd application component',
      '                      (default: workspace version of booking-http)',
      '  --output <file>     Output path (default: bookingd.cdx.json)',
      '  --package <name>    Root workspace package (default: booking-http)',
      '  --binary <name>     Application component name (default: bookingd)',
      '',
    ].join('\n'),
  );
  process.exit(exitCode);
}

function parseArgs(argv) {
  const options = { output: 'bookingd.cdx.json', package: 'booking-http', binary: 'bookingd' };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--help' || arg === '-h') usage(0);
    if (!['--target', '--version', '--output', '--package', '--binary'].includes(arg)) {
      console.error(`unknown argument: ${arg}`);
      usage(2);
    }
    const value = argv[index + 1];
    if (value === undefined || value.startsWith('--')) {
      console.error(`missing value for ${arg}`);
      usage(2);
    }
    options[arg.slice(2)] = value;
    index += 1;
  }
  return options;
}

function runCargoMetadata(target) {
  const args = ['metadata', '--locked', '--format-version', '1'];
  if (target) {
    args.push('--filter-platform', target, '--features', 'booking-http/store-postgres');
  }
  const raw = execFileSync('cargo', args, {
    cwd: ROOT,
    encoding: 'utf8',
    maxBuffer: 128 * 1024 * 1024,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  return JSON.parse(raw);
}

function purl(pkg) {
  return `pkg:cargo/${encodeURIComponent(pkg.name)}@${encodeURIComponent(pkg.version)}`;
}

function bomRef(pkg) {
  return purl(pkg);
}

function externalReferences(pkg) {
  const refs = [];
  if (pkg.repository) refs.push({ type: 'vcs', url: pkg.repository });
  if (pkg.homepage && pkg.homepage !== pkg.repository) refs.push({ type: 'website', url: pkg.homepage });
  return refs;
}

function component(pkg) {
  const item = {
    type: 'library',
    'bom-ref': bomRef(pkg),
    name: pkg.name,
    version: pkg.version,
    purl: purl(pkg),
    properties: [{ name: 'cargo:source', value: pkg.source ? pkg.source : 'workspace' }],
  };
  if (pkg.description) item.description = pkg.description;
  if (pkg.license) item.licenses = [{ license: { expression: pkg.license } }];
  const refs = externalReferences(pkg);
  if (refs.length > 0) item.externalReferences = refs;
  return item;
}

function main() {
  const options = parseArgs(process.argv.slice(2));
  const metadata = runCargoMetadata(options.target);
  const packages = new Map(metadata.packages.map((pkg) => [pkg.id, pkg]));
  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const rootPackage = metadata.packages.find((pkg) => pkg.name === options.package);
  if (!rootPackage) {
    console.error(`package ${options.package} not found in cargo metadata`);
    process.exit(1);
  }
  const version = options.version || rootPackage.version;

  // Normal + build dependencies only (dev-dependencies are not part of the shipped binary).
  const edges = (node) =>
    (node.deps || [])
      .filter((dep) => dep.dep_kinds.some((kind) => kind.kind === null || kind.kind === 'build'))
      .map((dep) => dep.pkg);

  const reachable = new Set();
  const stack = [rootPackage.id];
  while (stack.length > 0) {
    const id = stack.pop();
    if (reachable.has(id)) continue;
    reachable.add(id);
    const node = nodes.get(id);
    if (!node) continue;
    for (const dependency of edges(node)) stack.push(dependency);
  }

  const libraryIds = [...reachable].filter((id) => id !== rootPackage.id);
  const libraries = libraryIds
    .map((id) => packages.get(id))
    .filter(Boolean)
    .sort((left, right) =>
      left.name === right.name
        ? left.version.localeCompare(right.version)
        : left.name.localeCompare(right.name),
    );

  const components = libraries.map(component);
  const dependencies = [
    {
      ref: `pkg:cargo/${options.binary}@${encodeURIComponent(version)}`,
      dependsOn: (nodes.get(rootPackage.id)?.deps || [])
        .filter((dep) => dep.dep_kinds.some((kind) => kind.kind === null || kind.kind === 'build'))
        .map((dep) => packages.get(dep.pkg))
        .filter(Boolean)
        .map(bomRef)
        .sort(),
    },
    ...libraries.map((pkg) => {
      const node = nodes.get(pkg.id);
      const dependsOn = [
        ...new Set(
          (node ? edges(node) : [])
            .filter((id) => id !== rootPackage.id && reachable.has(id))
            .map((id) => packages.get(id))
            .filter(Boolean)
            .map(bomRef),
        ),
      ].sort();
      return { ref: bomRef(pkg), dependsOn };
    }),
  ];

  const digest = createHash('sha256')
    .update(JSON.stringify({ target: options.target || 'host', version, components }))
    .digest('hex');
  const serialNumber = `urn:uuid:${digest.slice(0, 8)}-${digest.slice(8, 12)}-5${digest.slice(13, 16)}-${
    ((parseInt(digest[16], 16) & 0x3) | 0x8).toString(16)
  }${digest.slice(17, 20)}-${digest.slice(20, 32)}`;

  const timestamp = process.env.SOURCE_DATE_EPOCH
    ? new Date(Number(process.env.SOURCE_DATE_EPOCH) * 1000).toISOString()
    : new Date().toISOString().replace(/\.\d{3}Z$/, 'Z');

  const sbom = {
    bomFormat: 'CycloneDX',
    specVersion: '1.5',
    serialNumber,
    version: 1,
    metadata: {
      timestamp,
      tools: {
        components: [{ type: 'application', name: TOOL_NAME, version: TOOL_VERSION }],
      },
      component: {
        type: 'application',
        'bom-ref': `pkg:cargo/${options.binary}@${encodeURIComponent(version)}`,
        name: options.binary,
        version,
        purl: `pkg:cargo/${options.package}@${encodeURIComponent(version)}`,
        properties: [
          { name: 'cargo:target', value: options.target || 'all' },
          { name: 'cargo:package', value: options.package },
        ],
      },
    },
    components,
    dependencies,
  };

  writeFileSync(options.output, `${JSON.stringify(sbom, null, 2)}\n`, 'utf8');
  console.log(
    `wrote ${options.output}: bookingd ${version} (${options.target || 'all targets'}), ${components.length} components`,
  );
}

main();
