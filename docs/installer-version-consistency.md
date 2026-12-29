# Installer version consistency

The POSIX and Windows installers download a launcher candidate to a separate file in the launcher's directory. By default, they verify its release checksum and signature before replacing the installed launcher; the explicit verification opt-out still bypasses those checks. They stage the `.version` marker and commit it only after the verified launcher is in place. The POSIX marker replacement is a same-directory rename; the installer keeps a copy of the previous executable and restores it if the marker commit fails. The POSIX stage cleanup keeps its temporary path in each subshell until the EXIT trap runs, including on macOS Bash 3.2. Windows also retains the previous executable until the marker replacement succeeds and restores it if that commit fails. The Go launcher also writes a same-directory temporary marker before renaming it over the previous marker. Its `ApplyUpdate` path takes a recovery copy of the current launcher immediately before replacement, restores it if the marker write fails, and retains the copy with its exact path in the error if restoration fails.

These steps address a partial installer download, failed binary verification, and a failed marker replacement. A failed initial download or verification leaves the old launcher and marker available. The Go updater retains legacy support for releases without a checksum manifest, so this change does not add a new integrity guarantee for those assets. The Windows synthetic commit-failure test also checks restoration of the previous launcher. Go failure injection checks binary and symlink restoration, directory refusal, and retention of the prior binary when restoration itself fails. The installer does not provide a multi-file transaction across configuration, images, executable and marker. Configuration files are updated earlier, and Docker pulls can fail after a successful launcher/marker commit. A failed pull now exits nonzero without the installation-success banner; rerunning the installer retries the missing images, but files already committed are not rolled back. An interrupted process or power loss during the final rename is not a complete recovery guarantee. Preserve the prior installation and data backup until the full v3 migration and rollback gate in [issue #1254](https://github.com/BitterSecurity/Decepticon/issues/1254) has a separate verified recovery receipt.

Local synthetic checks (no network or installed files):

```sh
bash tests/test_install_transaction.sh
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(wslpath -w tests/test_install_transaction.ps1)"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(wslpath -w tests/test_install_render_only.ps1)"
cd clients/launcher && go test ./internal/updater -run 'TestWriteVersion|TestApplyBinaryAndVersion|TestApplyUpdate_ConfigErrorPreservesVersion' -count=1
go test ./cmd -run TestUpdateCommandBoundary -count=1
```
