// Adapted from assistant-ui ApprovalCard (MIT, see LICENSE).
import { Button } from "@base-ui/react/button";
import { Check, ShieldCheck, X } from "lucide-react";
import { useId, useState } from "react";
import { useReceiptFocus } from "./receipt-focus";
import "./sample-approval.css";

export function SampleApproval() {
  const [state, decide] = useState<"request" | "allowed" | "denied">("request");
  const titleId = useId();
  const descriptionId = useId();
  const { receiptRef, focusHandlers } = useReceiptFocus<HTMLDivElement>();
  return <div {...focusHandlers} role="group" aria-labelledby={titleId}
    aria-describedby={descriptionId} className="sample-attachment sample-approval">
    <strong id={titleId}><ShieldCheck size={18} aria-hidden /> Export access review?</strong>
    <div id={descriptionId}>Staging · 2 findings · PDF<br />Simulation only. No file will be written.</div>
    {state === "request" ? <div className="approval-actions">
      <Button onClick={() => decide("denied")}>Deny</Button>
      <Button onClick={() => decide("allowed")}>Allow once</Button>
    </div> : <div ref={receiptRef} tabIndex={-1} role="status">
      {state === "allowed" ? <><Check size={16} aria-hidden /> Allowed once · Simulation</>
        : <><X size={16} aria-hidden /> Denied · Simulation</>}
    </div>}
  </div>;
}
