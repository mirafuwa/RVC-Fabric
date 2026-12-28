import { contentFor } from "../lib/diagnostics";
import { useEffect, useMemo, useState } from "react";
import { DownloadList, type DownloadListItem } from "mirafuwa-ui";
import { useI18n } from "../i18n";
import { invoke } from "../lib/invoke";
import { listen } from "../lib/listen";
import { dropListen } from "../lib/tauriListen";
import {
  cancelEngineCoreDownload,
  cancelExtraDownload,
  dismissFinished,
  dismissJob,
  useExtraJobs,
  type DownloadJob,
} from "../lib/extraJobs";
import { cancelStoreJob, storeJobLabel, useStoreJobs } from "../lib/storeJobs";

type Props = {
  activePage: string;
  orbSlot?: number;
  onOpenCommunityPage: () => void;
  onOpenDownloads: () => void;
};

type BridgeInstallEvent = {
  workId: number;
  status: string;
  installed: boolean;
  progress?: number | null;
  error?: string | null;
};

type BridgeJob = {
  workId: number;
  title: string;
  status: "run" | "done" | "error";
  percent?: number;
  message?: string;
};

const STORE_PREFIX = "store:";
const EXTRA_PREFIX = "extra:";
const BRIDGE_PREFIX = "bridge:";

function jobItem(job: DownloadJob): DownloadListItem {
  const percent = job.percent ?? (job.total ? ((job.done ?? 0) / job.total) * 100 : undefined);
  return {
    id: job.id,
    title: job.label,
    status: job.phase,
    percent,
    message: job.phase === "error" ? contentFor(job.error || "", "download").title : job.message,
  };
}

/**
 * 下载列表小球。社区页之外有下载时停在左下角，点开列出引擎资源、附加资源和
 * 社区作品的全部下载，每项单独取消。全部成功结束后自动收起；有失败时留在原地
 * 并亮红点，直到用户移除。
 */
export function CommunityDownloadOrb({
  activePage,
  orbSlot = 0,
  onOpenCommunityPage,
  onOpenDownloads,
}: Props) {
  useI18n();
  const store = useStoreJobs();
  const extras = useExtraJobs();
  const [bridgeJobs, setBridgeJobs] = useState<Record<number, BridgeJob>>({});
  const [minimized, setMinimized] = useState(true);

  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    let disposed = false;
    let un: (() => void) | undefined;
    void invoke<Array<{ workId: number; title: string; progress: number }>>(
      "community_bridge_active_installs",
    )
      .then((rows) => {
        if (disposed || !Array.isArray(rows) || !rows.length) return;
        setBridgeJobs((prev) => {
          const next = { ...prev };
          for (const row of rows) {
            next[row.workId] = {
              workId: row.workId,
              title: row.title || `Work #${row.workId}`,
              status: "run",
              percent: row.progress,
            };
          }
          return next;
        });
      })
      .catch(() => {});

    void listen<BridgeInstallEvent>("community-bridge-install", (ev) => {
      if (disposed) return;
      const p = ev.payload;
      if (!p || typeof p.workId !== "number") return;
      setBridgeJobs((prev) => {
        const cur = prev[p.workId];
        if (p.status === "installed") {
          const next = { ...prev };
          delete next[p.workId];
          return next;
        }
        return {
          ...prev,
          [p.workId]: {
            workId: p.workId,
            title: cur?.title || `Work #${p.workId}`,
            status: p.status === "error" ? "error" : "run",
            percent: typeof p.progress === "number" ? p.progress : cur?.percent,
            message: p.error || undefined,
          },
        };
      });
    })
      .then((fn) => {
        if (disposed) dropListen(fn);
        else un = fn;
      })
      .catch(() => {});

    return () => {
      disposed = true;
      dropListen(un);
    };
  }, []);

  const items = useMemo<DownloadListItem[]>(() => {
    const list = extras.jobs.map(jobItem);
    for (const id of store.running) {
      const p = store.prog[id];
      list.push({
        id: STORE_PREFIX + id,
        title: storeJobLabel(id),
        status: "run",
        percent: p?.percent,
        message: p?.message,
      });
    }
    for (const id of store.queued) {
      list.push({ id: STORE_PREFIX + id, title: storeJobLabel(id), status: "queued" });
    }
    for (const job of Object.values(bridgeJobs)) {
      list.push({
        id: `${BRIDGE_PREFIX}${job.workId}`,
        title: job.title,
        status: job.status,
        percent: job.percent,
        message: job.message,
      });
    }
    return list;
  }, [extras.jobs, store.running, store.queued, store.prog, bridgeJobs]);

  const running = items.some((item) => item.status === "run" || item.status === "queued" || item.status === "cancelling");
  const failed = items.some((item) => item.status === "error");

  // 全部成功结束：自动清掉，小球随之收起。有失败的留着给用户看。
  useEffect(() => {
    if (!running && !failed && extras.jobs.length > 0) dismissFinished();
  }, [running, failed, extras.jobs.length]);

  const open = activePage !== "community" && items.length > 0;

  const cancel = (id: string) => {
    if (id.startsWith(STORE_PREFIX)) cancelStoreJob(id.slice(STORE_PREFIX.length));
    else if (id.startsWith(BRIDGE_PREFIX)) {
      const wid = Number(id.slice(BRIDGE_PREFIX.length));
      if (Number.isFinite(wid)) void invoke("community_bridge_cancel_install", { workId: wid }).catch(() => {});
    } else if (id === "core") cancelEngineCoreDownload();
    else if (id.startsWith(EXTRA_PREFIX)) cancelExtraDownload(id.slice(EXTRA_PREFIX.length));
  };

  const dismiss = (id: string) => {
    if (id.startsWith(BRIDGE_PREFIX)) {
      const wid = Number(id.slice(BRIDGE_PREFIX.length));
      setBridgeJobs((prev) => {
        const next = { ...prev };
        delete next[wid];
        return next;
      });
      return;
    }
    dismissJob(id);
  };

  const hasExtras = extras.jobs.length > 0;
  return (
    <DownloadList
      open={open}
      items={items}
      minimized={minimized}
      onMinimizedChange={setMinimized}
      onCancel={cancel}
      onDismiss={dismiss}
      onClearFinished={() => {
        dismissFinished();
        setBridgeJobs((prev) => {
          const next: Record<number, BridgeJob> = {};
          for (const [k, v] of Object.entries(prev)) {
            if (v.status === "run") next[Number(k)] = v;
          }
          return next;
        });
      }}
      onOpenPage={() => {
        setMinimized(true);
        if (hasExtras) onOpenDownloads();
        else onOpenCommunityPage();
      }}
      slot={orbSlot}
      bottom={92}
    />
  );
}
