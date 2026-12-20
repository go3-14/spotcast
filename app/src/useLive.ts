import { useCallback, useEffect, useState } from "react";
import { EngineApi, type Settings, type StatusInfo } from "./engine";
import { pollDelay } from "./status";

export interface Live {
  status: StatusInfo | null;
  settings: Settings | null;
  /** Asks for both again now, for after a change. */
  refresh: () => void;
}

/**
 * The engine's status and settings, kept up to date. Polls only while the window is visible: at
 * once when it is shown, then every 2 s while work goes on and every 10 s when it does not. When
 * hidden, nothing is asked.
 */
export function useLive(api: EngineApi, visible: boolean): Live {
  const [status, setStatus] = useState<StatusInfo | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [nudge, setNudge] = useState(0);

  useEffect(() => {
    if (!visible) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let last: StatusInfo | null = null;
    const poll = async () => {
      try {
        const [s, c] = await Promise.all([api.status(), api.settings()]);
        if (stopped) return;
        last = s;
        setStatus(s);
        setSettings(c);
      } catch {
        if (stopped) return;
        last = null;
        setStatus(null);
      }
      if (stopped) return;
      timer = setTimeout(() => void poll(), pollDelay(true, last) ?? 0);
    };
    void poll();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [api, visible, nudge]);

  const refresh = useCallback(() => setNudge((n) => n + 1), []);
  return { status, settings, refresh };
}
