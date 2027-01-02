# Repository layout and compatibility

**Status** — proposal first drafted against [810b8047](https://github.com/BitterSecurity/Decepticon/tree/810b8047540cc206cfd181c8786605211a9fd337).
Only the behavior covered by code and tests is current. The [target map](roadmap.md#target-map) marks proposed paths explicitly. Its other entries are checked against the tree containing this document. The historical drafting revision is not the current implementation revision.

## Start here

1. Read [package ownership](packages.md) before moving source files.
2. Read [user data](data.md) before changing any persisted value or reader.
3. Read [versions and external compatibility](versions.md) before changing a package version or a published interface.
4. Consult the [change sequence](roadmap.md) for existing work and acceptance criteria.
5. Follow [review and verification](verification.md) for each independent change.
6. Check [external interface evidence](external-interfaces.md) before promising compatibility to a separate consumer.

The project uses a multi-language monorepo. Each package owns its implementation. When different languages need the same behavior, put examples of that behavior in [contracts](../../../contracts) with synthetic inputs. A client should be able to test its reader without the other client installed.

## Decision boundaries

| Question | Decision for this proposal | Reason |
| --- | --- | --- |
| Where should a Rust product package live? | A direct child of `crates/` with a clear Cargo owner | A single workspace check can cover product members |
| Does every directory need its own crate? | Start with a private module. Split when there is an independent consumer, executable or isolation requirement. | Extra packages add APIs and release obligations |
| Can private clients depend on a source path? | Support documented wire and data formats. Keep internal types and database tables private. | A directory move should be invisible to a client |
| Can a rename change a user's files? | Preserve file names, locations, encodings and access rules unless a separate migration is reviewed. | A source move must leave existing installations readable |
| Is a version string a compatibility test? | Record source revision, contract version and test evidence separately. | Identically numbered dependencies can expose different behavior |

## Record changes

Use the [ADR process](../../adr/README.md) for decisions that change ownership, public interfaces or supported behavior. Record the old decision, the new decision, surviving consumers, verification and unresolved differences. Keep proposed paths out of current installation instructions until they ship. Follow the [quality bar](../../QUALITY_BAR.md) and keep local investigation material, production data and private client code outside source control.
