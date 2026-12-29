import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "../lib/invoke";
import { Avatar, useMenu, useNotify, type MenuItem } from "mirafuwa-ui";
import { useI18n } from "../i18n";
import { openExternal } from "../lib/external";
import { Btn } from "./ui";

type CommunityLinks = { enabled: boolean; accountUrl: string | null };
type AccountStatus = {
  signedIn: boolean;
  authorId: string | null;
  displayName: string | null;
  email: string | null;
  offline: boolean;
};
export type AccountAction = "sign_in" | "sign_out";

export function useCommunityAccount(
  onAuthChanged?: (action: AccountAction) => void,
  onAuthEnded?: (action: AccountAction, succeeded: boolean) => void,
) {
  const [links, setLinks] = useState<CommunityLinks>();
  const [account, setAccount] = useState<AccountStatus>();
  const [loading, setLoading] = useState(true);
  const [action, setAction] = useState<AccountAction>();
  const inFlightRef = useRef(false);
  const onAuthChangedRef = useRef(onAuthChanged);
  const onAuthEndedRef = useRef(onAuthEnded);
  onAuthChangedRef.current = onAuthChanged;
  onAuthEndedRef.current = onAuthEnded;
  const { t } = useI18n();
  const { tip } = useNotify();

  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) {
      setLoading(false);
      return;
    }
    let active = true;
    async function load() {
      try {
        const next = await invoke<CommunityLinks>("community_links");
        if (!active || !next.enabled) return;
        setLinks(next);
        const status = await invoke<AccountStatus>("community_account_status");
        if (active) setAccount(status);
      } catch {
        // A missing session still lets the user sign in.
      } finally {
        if (active) setLoading(false);
      }
    }
    void load();
    return () => { active = false; };
  }, []);

  const run = useCallback(async (next: AccountAction) => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    setAction(next);
    let succeeded = false;
    try {
      const status = await invoke<AccountStatus>(
        next === "sign_in" ? "community_account_sign_in" : "community_account_sign_out",
      );
      setAccount(status);
      succeeded = true;
      onAuthChangedRef.current?.(next);
    } catch (error) {
      if (typeof error === "object" && error !== null && "code" in error && error.code === "canceled") return;
      tip(t(next === "sign_in" ? "community.signInFailed" : "community.signOutFailed"));
    } finally {
      inFlightRef.current = false;
      setAction(undefined);
      onAuthEndedRef.current?.(next, succeeded);
    }
  }, [t, tip]);

  return { links, account, loading, action, run };
}

export type CommunityAccount = ReturnType<typeof useCommunityAccount>;

export function CommunityActions({ auth }: { auth: CommunityAccount }) {
  const { t } = useI18n();
  const { tip } = useNotify();
  const menu = useMenu();
  const { links, account, loading, action, run } = auth;
  if (!links) return null;

  const name = account?.displayName || account?.email || t("community.account");
  const items: MenuItem[] = [];
  if (account?.email && account.email !== name) {
    items.push({ id: "email", label: account.email, disabled: true });
  }
  if (links.accountUrl) {
    const url = links.accountUrl;
    items.push({
      id: "account",
      label: t("community.manageAccount"),
      onSelect: () => void openExternal(url).catch(() => tip(t("community.linkFailed"))),
    });
  }
  items.push({
    id: "signOut",
    label: t("community.signOut"),
    onSelect: () => void run("sign_out"),
  });

  return (
    <>
      {account?.signedIn ? (
        <Btn
          busy={action === "sign_out"}
          ariaLabel={name}
          onClick={(event) => menu.open(event.currentTarget, items)}
        >
          <span className="flex items-center gap-2">
            <Avatar name={name} size={20} />
            <span className="block max-w-40 truncate" title={name}>{name}</span>
          </span>
        </Btn>
      ) : (
        <Btn
          disabled={loading}
          busy={action === "sign_in"}
          onClick={() => void run("sign_in")}
        >
          {t("community.signIn")}
        </Btn>
      )}
      {menu.node}
    </>
  );
}
