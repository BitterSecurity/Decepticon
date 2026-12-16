# Explicit desktop approval of reviewed scope

## User flow

The operator chats with Decepticon, opens scope review beside the conversation, corrects fields and prepares an exact candidate. The card shows the candidate's digest and complete RoE JSON. A separate **Approve scope** action opens a confirmation view containing the same work, candidate version and digest. Confirming calls the native WorkStore once. The browser preview never offers a working approval action. The result is visible after closing and reopening the work, including a publication failure that needs attention.

## Existing authority

`WorkStore::approve_roe(work_id, candidate_id, displayed_sha)` already checks the latest candidate, exact displayed digest, completed chat context, policy preflight and local publication. The desktop stdio protocol currently exposes proposal and latest candidate reads only. The UI must never write `plan/roe.json` itself or set an `approved` flag based on a local click.

## Shapes considered

1. Invoke the store's approval method from the existing candidate card and set a React `approved` boolean on success. This is short but loses authoritative state on restart, hides publication failures and risks the button using a stale candidate while a new chat turn is pending.
2. Add typed stdio and Tauri `roe_approve` and read-only `roe_approval` operations. The UI holds only an untrusted display state; the WorkStore owns approval. Confirmation sends `WorkId`, candidate ID and displayed digest, and the card reloads the authoritative result. Keep the browser preview clearly visual-only.

Choose shape 2. The protected store remains the sole approval authority, and the UI has one path for success, restart and recovery states.

## Data and behavior

`RoeApprovalView { candidate_id, sha256, policy_sha256, publication_state }` is returned by native approve/status calls. Status must come from the protected work index; it must not infer approval from a candidate or from `plan/roe.json` alone. A pending or needs-attention publication is displayed as such, never as approved. An old chat context, changed candidate, mismatched digest or later message must block the approval action in UI and in WorkStore. A repeated confirmation for the same candidate and digest may return the same authoritative approval; changing to a new candidate requires an explicit recovery flow.

Confirmation uses the exact candidate ID and SHA-256 visible at the time the dialog opens. Disable the action while a request is in flight. If the native request times out, reload status before inviting a retry because the publication outcome is uncertain. The card keeps the full JSON inspection available. No sandbox or run starts from approval alone.

## Verification

Exercise the stdio round-trip against a local WorkStore for approved, stale context, wrong digest and publication-needs-attention states. Typecheck React and render the desktop review and confirmation states at one desktop viewport in Ego Lite, with synthetic data labeled as preview. Then verify the native Tauri flow and a restart with the real sidecar. A browser-only preview cannot prove native approval.
