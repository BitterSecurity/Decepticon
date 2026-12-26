/** Manul `companion-chat.tsx` welcome block (Message align=start + assistant bubble). */
export function WelcomeMessage() {
  return (
    <div
      data-slot="message"
      data-align="start"
      className="welcome-card group/message relative flex w-full min-w-0 gap-2 text-sm"
      role="region"
      aria-label="Welcome"
    >
      <div data-slot="message-content" className="flex w-full min-w-0 flex-col gap-2.5 wrap-break-word">
        <div className="desktop-chat-message desktop-chat-message-assistant">
          <p>What would you like to assess?</p>
          <p>Tell Decepticon about an authorized engagement. Your first message creates local work.</p>
        </div>
      </div>
    </div>
  );
}