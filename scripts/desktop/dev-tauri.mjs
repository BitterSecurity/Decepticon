import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));

if (process.platform === 'win32') {
  const script = path.join(here, 'dev-tauri.ps1');
  const result = spawnSync(
    'powershell.exe',
    ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', script],
    { stdio: 'inherit', shell: false },
  );
  process.exit(result.status ?? 1);
}

const script = path.join(here, 'dev-tauri.sh');
const result = spawnSync('bash', [script], { stdio: 'inherit', shell: false });
process.exit(result.status ?? 1);