import { useCallback, useEffect, useRef, useState } from "react";
import { useNotify } from "mirafuwa-ui";
import { invoke } from "../lib/invoke";
import { useI18n } from "../i18n";

export type CommunityUnread = {
  total: number;
  reply: number;
  mention: number;
  like: number;
  system: number;
  signedIn: boolean;
};

const EMPTY_UNREAD: CommunityUnread = {
  total: 0,
  reply: 0,
  mention: 0,
  like: 0,
  system: 0,
  signedIn: false,
};

const INITIAL_DELAY_MS = 3_000;
const POLL_INTERVAL_MS = 180_000;
const FOCUS_THROTTLE_MS = 60_000;

function isDesktop(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function useCommunityUnread({
  activePage,
  onOpenInbox,
}: {
  activePage: string;
  onOpenInbox: () => void;
}) {
  const [unread, setUnread] = useState<CommunityUnread>(EMPTY_UNREAD);
  const { notice } = useNotify();
  const { t } = useI18n();

  const activePageRef = useRef(activePage);
  const onOpenInboxRef = useRef(onOpenInbox);
  const tRef = useRef(t);
  const baselineRef = useRef<number | null>(null);
  const inFlightRef = useRef(false);
  const lastFetchAtRef = useRef(0);
  const mountedRef = useRef(true);
  const prevPageRef = useRef(activePage);

  activePageRef.current = activePage;
  onOpenInboxRef.current = onOpenInbox;
  tRef.current = t;

  const refresh = useCallback(async () => {
    if (!isDesktop() || inFlightRef.current) return;
    inFlightRef.current = true;
    lastFetchAtRef.current = Date.now();
    try {
      const res = await invoke<CommunityUnread>("community_unread_count");
      if (!mountedRef.current || !res || typeof res.total !== "number") return;
      if (!res.signedIn) {
        baselineRef.current = null;
        setUnread(EMPTY_UNREAD);
        return;
      }
      const next: CommunityUnread = {
        total: Math.max(0, res.total),
        reply: Math.max(0, res.reply ?? 0),
        mention: Math.max(0, res.mention ?? 0),
        like: Math.max(0, res.like ?? 0),
        system: Math.max(0, res.system ?? 0),
        signedIn: true,
      };
      setUnread(next);
      const prev = baselineRef.current;
      baselineRef.current = next.total;
      if (prev !== null && next.total > prev && activePageRef.current !== "community") {
        notice({
          key: "community-unread",
          icon: "bell",
          title: tRef.current("community.newNotifications"),
          text: tRef.current("community.viewInbox"),
          onOpen: () => onOpenInboxRef.current(),
        });
      }
    } catch {
      // Unread polling is strictly best-effort.
    } finally {
      inFlightRef.current = false;
    }
  }, [notice]);

  useEffect(() => {
    mountedRef.current = true;
    if (!isDesktop()) return;

    const initialTimer = window.setTimeout(() => {
      void refresh();
    }, INITIAL_DELAY_MS);

    const intervalId = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void refresh();
      }
    }, POLL_INTERVAL_MS);

    const maybeRefresh = () => {
      if (document.visibilityState !== "visible") return;
      if (Date.now() - lastFetchAtRef.current < FOCUS_THROTTLE_MS) return;
      void refresh();
    };

    window.addEventListener("focus", maybeRefresh);
    document.addEventListener("visibilitychange", maybeRefresh);

    return () => {
      mountedRef.current = false;
      window.clearTimeout(initialTimer);
      window.clearInterval(intervalId);
      window.removeEventListener("focus", maybeRefresh);
      document.removeEventListener("visibilitychange", maybeRefresh);
    };
  }, [refresh]);

  useEffect(() => {
    const prev = prevPageRef.current;
    prevPageRef.current = activePage;
    if (!isDesktop() || prev === activePage) return;
    if (prev === "community" || activePage === "community") {
      void refresh();
    }
  }, [activePage, refresh]);

  return { total: unread.total, unread, refresh };
}
