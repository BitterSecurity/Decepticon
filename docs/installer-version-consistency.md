# Installer version consistency

The POSIX and Windows installers download a launcher candidate to a separate file in the launcher's directory. They verify its release checksum and signature before replacing the installed launcher. They stage the `.version` marker and commit it only after the verified launcher is in place. The POSIX marker replacement is a same-directory rename; the installer keeps a copy of the previous executable and restores it if the marker commit fails. Windows also retains the previous executable until the marker replacement succeeds and restores it if that commit fails. The Go launcher's `WriteVersion` also writes a same-directory temporary marker before renaming it over the previous marker.

These steps address a partial installer download, failed binary verification, and a failed marker replacement. A failed initial download or verification leaves the old launcher and marker available. The Windows synthetic commit-failure test also checks restoration of the previous launcher. The installer does not provide a multi-file transaction across configuration, images, executable and marker. Configuration files are updated earlier, and Docker pulls can fail after a successful launcher/marker commit. An interrupted process or power loss during the final rename is not a complete recovery guarantee. Preserve the prior installation and data backup until the full v3 migration and rollback gate in [issue #1254](https://github.com/BitterSecurity/Decepticon/issues/1254) has a separate verified recovery receipt.

Local synthetic checks (no network or installed files):

```sh
bash tests/test_install_transaction.sh
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(wslpath -w tests/test_install_transaction.ps1)"
cd clients/launcher && go test ./internal/updater -run 'TestWriteVersion|TestApplyUpdate_ConfigErrorPreservesVersion' -count=1
```
