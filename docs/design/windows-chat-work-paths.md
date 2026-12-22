# Native Windows chat work paths

The Windows work store must keep `workspace/<work-id>` and
`state/engagements/<work-id>` separate. A stored owner marker identifies a
recovered path but does not authorize execution.

Two implementation shapes were considered:

1. Check names with `std::fs`, create a temporary directory, then rename it.
   This leaves junction and parent replacement races between each name check
   and the following operation. `std::fs::rename` also does not express the
   no-replace guarantee required for a work ID.
2. Hold Win32 handles without delete sharing from the volume root through the
   work parents, reject reparse points at each component, create a private
   staging directory, and rename to an absolute path without replacement while
   the validated parent handle remains open. Reopen the final directories and
   compare volume and file IDs before moving the database state to
   `Interviewing`.

The second shape owns the path chain in the Windows provisioning module.
`WorkStore::open` must also set and verify a protected DACL for the trusted
state directory and SQLite database. Failure at either boundary leaves the
work in `Provisioning` or `NeedsAttention`; it cannot admit intake or a run.
When the work is already `Interviewing`, rechecking opens existing path
handles and verifies their ACLs and owner markers. It must not create a
missing parent or final directory.

The selected Win32 APIs and native test results are recorded in the
[verification record](../verification/rust-chat-work-provisioning-windows-20261217.md).
The handles protect publication and the
state transition only. Intake and execution must reopen and revalidate them
at admission.
