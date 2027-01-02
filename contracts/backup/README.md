# Offline workspace backup V1

[workspace-v1.json](workspace-v1.json) is a byte-for-byte example of
`manifest.json` from the [v3.0.0 Python writer](https://github.com/BitterSecurity/Decepticon/blob/d2623425816afd98e1b57d1af7d80e6bf6562627/scripts/workspace_backup.py).
It describes a synthetic tree under the bundle's `workspace/` directory.
The file contains the four bytes `61 62 63 0a` in hexadecimal.

| Relative path | Kind | Mode (octal) | Modification time (Unix nanoseconds) |
| --- | --- | --- | --- |
| `.` | directory | 0700 | 1700000000123456791 |
| `notes` | directory | 0750 | 1700000000123456790 |
| `notes/메모.txt` | file | 0640 | 1700000000123456789 |

The encoded modes are decimal integers. Keep the times as exact integers.
Rounding them to a floating-point number can make different timestamps
indistinguishable. Readers compare the inventory with the original manifest
bytes, including JSON escapes, spacing and the final line feed. Reformatting
the example changes the contract test.

The [compatibility suite](../../tests/ci/verify_workspace_backup_rust.py)
checks the [Python](../../scripts/workspace_backup.py) and
[Rust](../../crates/backup/src/bin/workspace_backup/offline/manifest.rs)
writers against this fixed example. Each reader also restores the other
writer's bundle. Keep this example when adding another format version.

This example covers offline files only. It does not describe the PostgreSQL
snapshot format, ownership, ACLs, extended attributes or any service API.
