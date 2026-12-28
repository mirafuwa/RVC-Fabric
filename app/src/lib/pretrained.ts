import { invoke } from "./invoke";

export type OfficialPretrained = {
  id: string;
  name: string;
  sampleRate: "32k" | "40k" | "48k";
  arch: string;
  f0: boolean;
  official: true;
  ready: boolean;
};

export type CustomPretrained = {
  schemaVersion: number;
  id: string;
  name: string;
  sampleRate: "32k" | "40k" | "48k";
  arch: string;
  f0: boolean;
  gFile: string;
  dFile: string;
  gSha256: string;
  dSha256: string;
  author?: string;
  version?: string;
  mirafuwaWorkId?: number;
  compatSpec?: string;
  sourceUrl?: string;
  license?: string;
  sizeBytes?: number;
  gPath?: string;
  dPath?: string;
  official?: false;
  ready?: boolean;
};

export type PretrainedList = {
  official: OfficialPretrained[];
  items: CustomPretrained[];
};

export function officialPretrainedId(sr: string): string {
  return `official-rvc-v2-${sr}`;
}

export async function listPretrained(): Promise<PretrainedList> {
  try {
    const res = await invoke<PretrainedList>("pretrained_list");
    return {
      official: Array.isArray(res?.official) ? res.official : [],
      items: Array.isArray(res?.items) ? res.items : [],
    };
  } catch {
    return { official: [], items: [] };
  }
}

/**
 * Interactive local import:
 * - Pick 1 `.zip` -> `pretrained_import_zip`
 * - Pick 2 `.pth` files -> `pretrained_import_files`
 * - Pick 1 `.pth` file -> prompt once more for the matching second `.pth` file
 */
export async function importPretrainedInteractive(): Promise<CustomPretrained | null> {
  const picked = await invoke<{ files?: string[] }>("pretrained_pick_files", { mode: "auto" });
  const files = Array.isArray(picked?.files) ? picked.files.filter(Boolean) : [];
  if (files.length === 0) return null;

  const zipFile = files.find((f) => f.toLowerCase().endsWith(".zip"));
  if (zipFile) {
    return invoke<CustomPretrained>("pretrained_import_zip", { zipPath: zipFile });
  }

  const pths = files.filter((f) => f.toLowerCase().endsWith(".pth"));
  if (pths.length >= 2) {
    return invoke<CustomPretrained>("pretrained_import_files", {
      gPath: pths[0],
      dPath: pths[1],
    });
  }

  if (pths.length === 1) {
    const second = await invoke<{ file?: string | null }>("pretrained_pick_files", { mode: "pth" });
    if (!second?.file) return null;
    return invoke<CustomPretrained>("pretrained_import_files", {
      gPath: pths[0],
      dPath: second.file,
    });
  }

  return null;
}

export async function removePretrained(id: string): Promise<{ ok: boolean; freed_bytes?: number }> {
  return invoke<{ ok: boolean; freed_bytes?: number }>("pretrained_remove", { id });
}
