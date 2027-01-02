# OSS v3.0.0 document audit

This audit covers every tracked Markdown or text file visible in the public
repository. The starting tree had **1,096** such files; after removing two
obsolete guides, **1,094** remained before this report was added. The
published v3.0.0 tag resolves to
`d2623425816afd98e1b57d1af7d80e6bf6562627`. Release behavior was checked
against that tag's Compose, launcher, TUI registry, Quantum operator API, and
MCP bridge. A source file alone is not proof that a published image behaves as
described; installed-product QA is tracked separately.

The `docs/` tree also contains 35 JSON receipts, one CSV audit, five PNG
screenshots, and one Python helper beyond its Markdown/text files. The JSON
and CSV parsed, and the PNG signatures were checked. These are dated evidence
or supporting artifacts, not current installation instructions; their
observations and images were retained.

## Inventory and disposition

The inventory uses `git ls-files '*.md' '*.txt'`, excluding the two obsolete
documents removed in this PR. Each path was classified and searched for
release-specific claims, removed UI/service names, Python-only commands, and
local links. Maintained guides and every flagged entry were then checked
against the relevant v3 source or release boundary.

| Surface | Files | Disposition |
| --- | ---: | --- |
| Maintained guides and design entry points under `docs/` | 111 | Update v3 operating instructions; retain explicit future designs and bounded migration references. |
| Dated decisions, verification, archive, research and proposals under `docs/` | 288 | Preserve observations at their recorded revision. Label records that could be mistaken for current instructions and repair dead source links without rewriting their results. |
| Runtime skills and Python prompt/workflow assets | 385 | Search all for release-path claims and broken local references; fix the invalid supply-chain documentation link. Technique content is not treated as a v3 installer guide. |
| Quantum prompt/workflow/data assets | 48 | Search all for removed release-path claims; keep runtime instructions and provenance intact. |
| Benchmark result records | 201 | Preserve measurements and traces. Mark missing local evidence folders instead of linking to paths that are absent. |
| Benchmark guides and measurement/design records | 14 | Mark the Python/source benchmark boundary; retain dated resource measurements and their limits. |
| Root policies and guides | 12 | Align the three READMEs and telemetry guide with v3; retain release and security policy history. |
| Package guides and notices | 11 | Distinguish the Python framework from the installed Rust server; repair the package README link. |
| Quantum guide and data | 4 | Replace the obsolete runtime migration README with a current entry point. |
| Other guides/fixtures | 15 | Check examples, external coding-agent skill, telemetry gateway, and test/fixture documentation. |
| Test fixtures | 5 | Retain as test inputs, not operating instructions. |
| **Total** | **1,094** | |

## Corrections made

- Removed the shared Compose sandbox guide and the superseded Rust phase
  roadmap. Current references now point to the OpenShell guide and the
  consolidated Quantum design. Git history retains the old text.
- Corrected current CLI/TUI, MCP, telemetry, Blue, plugin, install, and agent
  architecture guidance for the published v3.0.0 new-install path. The
  separate Python framework and historical v2 release are named explicitly
  where their commands still matter.
- Corrected the external coding-agent skill: `/blue up` and `/blue stop` show
  host instructions, while Quantum plugin enable/disable calls report
  unsupported. Updated code comments that implied the removed web dashboard
  was an active OSS client.
- Removed a misleading `:latest` LiteLLM image-content claim. The v3 Dockerfile
  is cited as source; a pulled image needs digest-based verification.
- Removed unverified fixed disk minimums from the setup guide; published-image
  extraction headroom depends on the Docker storage driver.
- Repaired valid local document links across the maintained guides and dated
  records. Missing benchmark workspaces and result folders are now stated as
  missing, without changing the reported scores or traces.

The dated MCP audit, Stage A1/A2 design records, ADRs, verification receipts,
and benchmark results remain visible as historical evidence. Their old
Python, web, or shared-sandbox observations are not instructions to operate
v3.0.0. The [documentation index](README.md) points to maintained guides.

## Verification limits

The local-link sweep removes fenced code before checking Markdown links and
checks local image/HTML references separately. On the updated tree it checked
1,165 local Markdown links and 167 image/HTML references in 1,071 Markdown
files (including this report). The only two unresolved regex matches were
JavaScript payload examples on line 250 of the XSS skill, not document links.
It does not verify external
web URLs or the technical accuracy of every offensive technique in the skill
corpus. The benchmark numbers in dated records were not remeasured here.
The published-image installation, TUI model exchange, MCP calls, and v2/v3
resource comparison require their own runtime receipts; this document audit
does not mark those checks as passed.
