import { useCallback, useEffect, useRef, useState, memo } from "react";
import { listen } from "@tauri-apps/api/event";
import { Icon, SearchBox, usePageActive } from "mirafuwa-ui";
import { invoke } from "../lib/invoke";
import { openExternal } from "../lib/external";
import { Btn, PagePad } from "../components/ui";
import { CommunityActions, useCommunityAccount } from "../components/CommunityActions";
import { ExtrasPanel, type ExtrasFilter } from "../components/ExtrasDialog";
import { SegmentControl } from "../components/SegmentControl";
import { useI18n } from "../i18n";

type CommunityTab = "community" | "downloads";

type CommunityProps = {
  loading?: boolean;
  onReload?: () => void;
  downloadReason?: string;
  extrasFilter?: ExtrasFilter;
  scrollToDownloads?: number;
  /** Optional relative path inside Mirafuwa-Web (e.g. "/w/new?fromHost=1"). */
  targetPath?: string | null;
  targetPathNonce?: number;
  /** Optional auth-gated target path to open after native sign-in succeeds. */
  pendingSignInPath?: string | null;
  pendingSignInNonce?: number;
  /** True whenever any host modal/dialog/overlay is open, so the native child webview hides immediately. */
  overlayOpen?: boolean;
  unreadCount?: number;
  onRefreshUnread?: () => void;
};

const COMMUNITY_FALLBACK_URL = "https://www.mirafuwa.com/";

function sanitizeSignInNext(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || !trimmed.startsWith("/") || trimmed.startsWith("//") || trimmed.includes("\\")) {
    return null;
  }
  if (/[\x00-\x1f\x7f]/.test(trimmed)) return null;
  const pathname = trimmed.split(/[?#]/, 1)[0].toLowerCase();
  if (pathname === "/auth" || pathname.startsWith("/auth/") || pathname === "/api" || pathname.startsWith("/api/")) {
    return null;
  }
  return trimmed;
}

function mapWebLocale(appLocale: string): string {
  const lower = appLocale.toLowerCase();
  if (lower.startsWith("zh-tw") || lower.startsWith("zh-hk") || lower.startsWith("zh-hant")) return "zh-TW";
  if (lower.startsWith("zh")) return "zh-CN";
  if (lower.startsWith("ja")) return "ja";
  return "en";
}

function hasVisibleHostDialog(): boolean {
  const nodes = document.querySelectorAll<HTMLElement>(
    '[role="dialog"], [role="alertdialog"], [aria-modal="true"]',
  );
  for (const el of nodes) {
    if (el.hasAttribute("inert") || el.hidden) continue;
    if (
      el.classList.contains("pop-out") ||
      el.classList.contains("drawer-out") ||
      el.classList.contains("fade-out")
    ) {
      continue;
    }
    const style = window.getComputedStyle(el);
    if (style.display === "none" || style.visibility === "hidden") continue;
    const rect = el.getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) return true;
  }
  return false;
}

function CommunityPageImpl({
  loading = false,
  onReload,
  downloadReason = "",
  extrasFilter = "all",
  scrollToDownloads = 0,
  targetPath = null,
  targetPathNonce = 0,
  pendingSignInPath = null,
  pendingSignInNonce = 0,
  overlayOpen = false,
  unreadCount = 0,
  onRefreshUnread,
}: CommunityProps) {
  const { t, locale } = useI18n();
  const webLang = mapWebLocale(locale);
  const pageActive = usePageActive();
  const [tab, setTab] = useState<CommunityTab>(() => (scrollToDownloads > 0 ? "downloads" : "community"));
  const [searchQuery, setSearchQuery] = useState("");
  const [embedError, setEmbedError] = useState("");
  const [domModalOpen, setDomModalOpen] = useState(false);
  const [reloadNonce, setReloadNonce] = useState(0);
  const slotRef = useRef<HTMLDivElement | null>(null);
  const prevScrollReq = useRef(scrollToDownloads);
  const prevPathNonce = useRef(targetPathNonce);
  const prevSignInNonce = useRef(0);
  const prevLang = useRef(webLang);
  const pendingForceReload = useRef(false);
  const pendingSignOut = useRef(false);
  const pendingPath = useRef<string | null>(targetPath);
  const pendingSignInNext = useRef<string | null>(null);
  const inboxRefreshTimer = useRef<number | undefined>(undefined);

  const auth = useCommunityAccount(
    (action) => {
      if (action === "sign_in") {
        if (pendingSignInNext.current) {
          pendingPath.current = pendingSignInNext.current;
          pendingSignInNext.current = null;
        }
        pendingSignOut.current = false;
      } else {
        pendingSignInNext.current = null;
        pendingSignOut.current = true;
      }
      pendingForceReload.current = true;
      setReloadNonce((n) => n + 1);
      onRefreshUnread?.();
    },
    (action, succeeded) => {
      if (action === "sign_in" && !succeeded) {
        pendingSignInNext.current = null;
        pendingPath.current = null;
      }
    },
  );

  const { run: runAuth } = auth;

  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    let active = true;
    let unlisten: (() => void) | undefined;
    void listen<{ next?: string }>("community-request-sign-in", (event) => {
      if (!active) return;
      const next = sanitizeSignInNext(event.payload?.next);
      if (next) pendingSignInNext.current = next;
      void runAuth("sign_in");
    }).then((fn) => {
      if (active) unlisten = fn;
      else fn();
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [runAuth]);

  useEffect(() => {
    if (scrollToDownloads && scrollToDownloads !== prevScrollReq.current) {
      prevScrollReq.current = scrollToDownloads;
      setTab("downloads");
    }
  }, [scrollToDownloads]);

  useEffect(() => {
    if (targetPathNonce && targetPathNonce !== prevPathNonce.current) {
      prevPathNonce.current = targetPathNonce;
      pendingPath.current = targetPath || null;
      setTab("community");
      setReloadNonce((n) => n + 1);
    }
  }, [targetPath, targetPathNonce]);

  useEffect(() => {
    if (pendingSignInNonce && pendingSignInNonce !== prevSignInNonce.current) {
      prevSignInNonce.current = pendingSignInNonce;
      const next = sanitizeSignInNext(pendingSignInPath);
      if (next) {
        pendingSignInNext.current = next;
        setTab("community");
        void runAuth("sign_in");
      }
    }
  }, [pendingSignInPath, pendingSignInNonce, runAuth]);

  useEffect(() => {
    if (prevLang.current !== webLang) {
      prevLang.current = webLang;
      pendingForceReload.current = true;
      setReloadNonce((n) => n + 1);
    }
  }, [webLang]);

  // Watch DOM dialogs/menus so native child webview never paints over host popups.
  useEffect(() => {
    if (!pageActive) {
      setDomModalOpen(false);
      return;
    }
    const check = () => setDomModalOpen(hasVisibleHostDialog());
    check();
    const observer = new MutationObserver(check);
    observer.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["role", "aria-modal", "inert", "hidden", "class", "style", "data-shown"],
    });
    return () => observer.disconnect();
  }, [pageActive]);

  const shouldShowWebview =
    pageActive && tab === "community" && !overlayOpen && !domModalOpen;

  const syncWebview = useCallback(
    async (visible: boolean, explicitForce = false) => {
      if (!("__TAURI_INTERNALS__" in window)) return;
      const el = slotRef.current;
      const rect = el?.getBoundingClientRect();
      const x = rect ? Math.max(0, rect.left) : 0;
      const y = rect ? Math.max(0, rect.top) : 0;
      const width = rect ? Math.max(1, rect.width) : 1;
      const height = rect ? Math.max(1, rect.height) : 1;
      const force = explicitForce || pendingForceReload.current;
      const signOut = visible ? pendingSignOut.current : false;
      const path = visible ? pendingPath.current : null;
      if (visible) {
        pendingForceReload.current = false;
        pendingSignOut.current = false;
        pendingPath.current = null;
      }
      try {
        await invoke("community_webview_sync", {
          x,
          y,
          width,
          height,
          visible,
          path,
          forceReload: force,
          lang: webLang,
          signOut,
        });
        if (visible) setEmbedError("");
      } catch (err) {
        if (visible) setEmbedError(err instanceof Error ? err.message : String(err));
      }
    },
    [webLang],
  );

  useEffect(() => {
    if (!shouldShowWebview) {
      void syncWebview(false, false);
      return;
    }
    const el = slotRef.current;
    if (!el) return;

    let raf = 0;
    let settleRaf = 0;
    let settledOnce = false;

    const isOnScreen = () => {
      const r = el.getBoundingClientRect();
      return r.width > 20 && r.height > 20 && Math.abs(r.left) < 2;
    };

    const syncWhenSettled = () => {
      if (settleRaf) cancelAnimationFrame(settleRaf);
      const tick = () => {
        settleRaf = 0;
        if (!isOnScreen()) {
          // PageHost horizontal slide animation is still moving this pane into place.
          settleRaf = requestAnimationFrame(tick);
          return;
        }
        settledOnce = true;
        void syncWebview(true, false);
      };
      if (isOnScreen()) {
        settledOnce = true;
        void syncWebview(true, false);
      } else {
        settleRaf = requestAnimationFrame(tick);
      }
    };

    const schedule = () => {
      if (!settledOnce) {
        syncWhenSettled();
        return;
      }
      if (raf) cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        raf = 0;
        if (isOnScreen()) void syncWebview(true, false);
      });
    };

    syncWhenSettled();
    const ro = new ResizeObserver(schedule);
    ro.observe(el);
    window.addEventListener("resize", schedule);
    return () => {
      if (raf) cancelAnimationFrame(raf);
      if (settleRaf) cancelAnimationFrame(settleRaf);
      ro.disconnect();
      window.removeEventListener("resize", schedule);
    };
  }, [shouldShowWebview, reloadNonce, syncWebview]);

  // Always hide child webview on unmount.
  useEffect(() => {
    return () => {
      if (inboxRefreshTimer.current !== undefined) {
        window.clearTimeout(inboxRefreshTimer.current);
      }
      if ("__TAURI_INTERNALS__" in window) {
        void invoke("community_webview_sync", {
          x: 0,
          y: 0,
          width: 1,
          height: 1,
          visible: false,
          path: null,
          forceReload: false,
        }).catch(() => {});
      }
    };
  }, []);

  const handleRefresh = () => {
    onReload?.();
    if (tab === "community") {
      pendingForceReload.current = true;
      setReloadNonce((n) => n + 1);
    }
  };

  const handleBack = () => {
    void invoke("community_webview_back").catch(() => {});
  };

  const handleOpenInbox = () => {
    pendingPath.current = "/m";
    setTab("community");
    setReloadNonce((n) => n + 1);
    if (inboxRefreshTimer.current !== undefined) {
      window.clearTimeout(inboxRefreshTimer.current);
    }
    inboxRefreshTimer.current = window.setTimeout(() => {
      inboxRefreshTimer.current = undefined;
      onRefreshUnread?.();
    }, 2500);
  };

  const handleSearchSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    const q = searchQuery.trim();
    pendingPath.current = q ? `/search?q=${encodeURIComponent(q)}` : "/";
    setTab("community");
    setReloadNonce((n) => n + 1);
  };

  return (
    <div className="h-full flex flex-col min-h-0">
      <div
        className={`shrink-0 flex items-center justify-between gap-3 px-6 py-3 ${
          tab === "community" ? "w-full max-w-[1200px] mx-auto" : ""
        }`}
      >
        <SegmentControl<CommunityTab>
          role="tablist"
          value={tab}
          onChange={setTab}
          options={[
            { id: "community", label: t("s.a8776899a4") },
            { id: "downloads", label: t("s.1252c81119") },
          ]}
        />
        {tab === "community" ? (
          <div className="flex items-center gap-2 min-w-0 flex-1 max-w-[400px]">
            <Btn
              ariaLabel={t("s.communityBack")}
              className="shrink-0 px-2.5"
              onClick={handleBack}
            >
              <Icon name="back" size={14} />
            </Btn>
            <form onSubmit={handleSearchSubmit} className="min-w-0 flex-1">
              <SearchBox full value={searchQuery} onChange={setSearchQuery} />
            </form>
          </div>
        ) : null}
        <div className="flex items-center gap-2 shrink-0">
          {auth.account?.signedIn ? (
            <Btn
              ariaLabel={t("community.inbox")}
              className="shrink-0 px-2.5"
              onClick={handleOpenInbox}
            >
              <span className="inline-flex items-center gap-1.5" title={t("community.inbox")}>
                <Icon name="bell" size={14} />
                {unreadCount > 0 ? (
                  <span className="text-xs font-medium tabular-nums text-[var(--accent)] leading-none">
                    {unreadCount > 99 ? "99+" : unreadCount}
                  </span>
                ) : null}
              </span>
            </Btn>
          ) : null}
          <CommunityActions auth={auth} />
          <Btn onClick={handleRefresh} disabled={loading}>
            {loading ? t("s.d47379f917") : t("s.38108eaa1d")}
          </Btn>
        </div>
      </div>

      {tab === "community" ? (
        <div ref={slotRef} className="flex-1 min-h-0 relative bg-[var(--bg)]">
          {embedError || !("__TAURI_INTERNALS__" in window) ? (
            <div className="h-full flex flex-col items-center justify-center gap-3 px-6 text-center">
              <p className="m-0 text-[15px] font-medium text-[var(--ink)]">
                {t("s.communityEmbedUnavailable")}
              </p>
              {embedError ? (
                <p className="m-0 max-w-[440px] text-[12.5px] text-[var(--meta)] break-words">
                  {embedError}
                </p>
              ) : null}
              <div className="flex items-center gap-2 mt-1">
                <Btn primary onClick={handleRefresh}>
                  {t("s.38108eaa1d")}
                </Btn>
                <Btn onClick={() => void openExternal(COMMUNITY_FALLBACK_URL)}>
                  {t("s.communityOpenBrowser")}
                </Btn>
              </div>
            </div>
          ) : null}
        </div>
      ) : (
        <div className="flex-1 min-h-0 overflow-y-auto">
          <PagePad>
            <div id="download-models" className="scroll-mt-4">
              <ExtrasPanel filter={extrasFilter} reason={downloadReason} />
            </div>
          </PagePad>
        </div>
      )}
    </div>
  );
}

/**
 * Memoised: App re-renders on every engine status tick (2.5x a second while
 * converting). Without this the whole page tree was rebuilt each time for a
 * mic-level change that only the dock cares about.
 */
export const CommunityPage = memo(CommunityPageImpl);
