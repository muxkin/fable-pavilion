import { officialProducts } from './native-package-contract.mjs';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { chmod, cp, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { macSignApp, macSignDmg, windowsSign } from './native-signing.mjs';

const appId = 'org.agent-space.adapter';
const macBundleName = 'Agent Space Adapter';
const displayName = { en: 'Fable Pavilion Adapter', zh: '子虚亭适配器' };
const icon = resolve('src/web/public/app-icons/wuyou-512.png');
const program = 'agent-space-native';
export const linuxGlibcMinor = 35;

export async function buildInstaller(platform, source, version, output, signed = false) {
  const stage = await mkdtemp(join(tmpdir(), 'agent-space-native-installer-'));
  try {
    if (platform === 'linux') {
      const previous = process.umask(0o022);
      try {
        await buildDeb(stage, source, version, output);
      } finally {
        process.umask(previous);
      }
    } else if (platform === 'win32') {
      const installed = join(
        process.env['ProgramFiles(x86)'] ?? 'C:\\Program Files (x86)',
        'NSIS',
        'makensis.exe',
      );
      const compiler = process.platform === 'win32' && existsSync(installed) ? installed : 'makensis';
      const define = process.platform === 'win32' ? '/D' : '-D';
      run(compiler, [
        `${define}PACKAGE_DIR=${source}`,
        `${define}OUTPUT_FILE=${output}`,
        `${define}VERSION=${version}`,
        ...(existsSync(join(source, 'official-plugins')) ? [`${define}OFFICIAL_PLUGINS`] : []),
        `${define}APP_ICON=${resolve('assets/branding/zixuting/wuyou.ico')}`,
        resolve('desktop/native/installer.nsi'),
      ]);
      if (signed) windowsSign(output);
    } else {
      await buildDmg(stage, source, version, output, signed);
    }
  } finally {
    await rm(stage, { recursive: true, force: true });
  }
}

async function buildDeb(stage, source, version, output) {
  await chmod(stage, 0o755);
  const locations = {
    DEBIAN: [],
    'usr/bin': [program],
    'usr/share/doc/agent-space-native': ['README.txt', 'LICENSE', 'THIRD-PARTY-NOTICES.txt'],
  };
  for (const [directory, files] of Object.entries(locations)) {
    await mkdir(join(stage, directory), { recursive: true });
    for (const file of files) await cp(join(source, file), join(stage, directory, file));
  }
  const bundled = await copyPlugins(source, join(stage, 'usr/lib/agent-space-native'));
  const codex = 'codex/agent-space-adapter-codex';
  const sharedAction = bundled && existsSync(join(bundled, codex))
    ? (await readFile('desktop/native/src/desktop_shell/shared-action.desktop.in', 'utf8'))
        .replaceAll('@PLUGIN@', '/usr/lib/agent-space-native/official-plugins/' + codex)
    : '';
  await writeFile(
    join(stage, 'DEBIAN/control'),
    `Package: agent-space-native
Version: ${version}
Architecture: amd64
Maintainer: Agent Space contributors
Section: utils
Priority: optional
Depends: libc6 (>= 2.${linuxGlibcMinor}), libgcc-s1
Recommends: pkexec
Description: Fable Pavilion desktop adapter
 Connects local Agent sessions to the Fable Pavilion workbench.
`,
  );
  const icons = 'usr/share/icons/hicolor/512x512/apps';
  await mkdir(join(stage, icons), { recursive: true });
  await cp(icon, join(stage, icons, appId + '.png'));
  const applications = join(stage, 'usr/share/applications');
  await mkdir(applications, { recursive: true });
  await writeFile(
    join(applications, appId + '.desktop'),
    `[Desktop Entry]
Type=Application
Name=${displayName.en}
Name[zh]=${displayName.zh}
Exec=/usr/bin/${program}
Icon=${appId}
StartupWMClass=${appId}
Terminal=false
Categories=Utility;
${sharedAction}`,
  );
  run('dpkg-deb', ['--root-owner-group', '-Zzstd', '--build', stage, output]);
}

async function buildDmg(stage, source, version, output, signed) {
  const volume = join(stage, 'volume');
  const app = join(volume, macBundleName + '.app');
  const contents = join(app, 'Contents');
  const resources = join(contents, 'Resources');
  await mkdir(join(contents, 'MacOS'), { recursive: true });
  await mkdir(resources);
  await cp(join(source, program), join(contents, 'MacOS', program));
  for (const file of ['README.txt', 'LICENSE', 'THIRD-PARTY-NOTICES.txt'])
    await cp(join(source, file), join(resources, file));
  const bundled = await copyPlugins(source, resources);
  const iconset = join(stage, 'AgentSpace.iconset');
  await mkdir(iconset);
  for (const size of [16, 32, 128, 256, 512]) {
    for (const scale of [1, 2]) {
      const pixels = String(size * scale);
      run('sips', [
        '-z',
        pixels,
        pixels,
        icon,
        '--out',
        join(iconset, `icon_${size}x${size}${scale === 2 ? '@2x' : ''}.png`),
      ]);
    }
  }
  run('iconutil', ['-c', 'icns', iconset, '-o', join(resources, 'AgentSpace.icns')]);
  await writeFile(
    join(contents, 'Info.plist'),
    `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleIdentifier</key><string>${appId}</string>
  <key>CFBundleName</key><string>${macBundleName}</string>
  <key>CFBundleDisplayName</key><string>${macBundleName}</string>
  <key>CFBundleExecutable</key><string>${program}</string>
  <key>CFBundleIconFile</key><string>AgentSpace.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSHasLocalizedDisplayName</key><true/>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
`,
  );
  const plists = [join(contents, 'Info.plist')];
  // Finder matches the base display name to the bundle filename before selecting a translation.
  for (const language of ['en', 'zh-Hans', 'zh-Hant']) {
    const folder = join(resources, `${language}.lproj`);
    const info = join(folder, 'InfoPlist.strings');
    const name = JSON.stringify(language === 'en' ? displayName.en : displayName.zh);
    await mkdir(folder);
    await writeFile(info, `"CFBundleName" = ${name};\n"CFBundleDisplayName" = ${name};\n`);
    plists.push(info);
  }
  run('plutil', ['-lint', ...plists]);
  if (signed) await macSignApp(app, stage, () => refreshPluginHashes(bundled));
  else {
    if (bundled) {
      for (const product of officialProducts)
        run('codesign', ['--force', '--sign', '-', join(bundled, product, 'agent-space-adapter-' + product)]);
      await refreshPluginHashes(bundled);
    }
    run('codesign', ['--force', '--sign', '-', app]);
  }
  run('codesign', ['--verify', '--deep', '--strict', app]);
  await symlink('/Applications', join(volume, 'Applications'));
  run('hdiutil', ['create', '-volname', macBundleName, '-srcfolder', volume, '-format', 'UDZO', output]);
  if (signed) macSignDmg(output);
}

async function copyPlugins(source, parent) {
  const packaged = join(source, 'official-plugins');
  if (!existsSync(packaged)) return undefined;
  const installed = join(parent, 'official-plugins');
  await mkdir(parent, { recursive: true });
  await cp(packaged, installed, { recursive: true });
  return installed;
}

export async function refreshPluginHashes(bundled) {
  if (!bundled) return;
  for (const product of officialProducts) {
    const directory = join(bundled, product);
    const path = join(directory, 'adapter.json');
    const manifest = JSON.parse(await readFile(path, 'utf8'));
    manifest.sha256 = createHash('sha256').update(await readFile(join(directory, manifest.entry))).digest('hex');
    await writeFile(path, JSON.stringify(manifest, null, 2) + '\n');
  }
}

function run(command, args) {
  execFileSync(command, args, { stdio: 'inherit' });
}
