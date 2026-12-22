import { useEffect, useRef } from "react";
import type { AvatarDefinition } from "open-bot-avatar";
import { mountAvatar, type MountedAvatar } from "open-bot-avatar/dom";
import { glass } from "open-bot-avatar/materials/glass";

export function AgentAvatar({ definition, color, size, label, still = false }: { definition: AvatarDefinition; color: string; size: number; label: string; still?: boolean }) {
  const host = useRef<HTMLDivElement>(null);
  const mounted = useRef<MountedAvatar | null>(null);
  useEffect(() => {
    mounted.current = mountAvatar(host.current!, { definition, color, material: glass, state: "idle", still, reducedMotion: "system", label });
    return () => { mounted.current?.destroy(); mounted.current = null; };
  }, [definition, color, label, still]);
  return <div className="agent-avatar" ref={host} style={{ width: size, height: size }} />;
}
