import { signal } from "@preact/signals";
import { api } from "../api/client";

export interface Category {
  name: string;
  save_path: string;
  mode: "race" | "hoard";
}

/** Null until they are read. The last ones stay while they are read again. */
export const categories = signal<readonly Category[] | null>(null);
export const tags = signal<readonly string[] | null>(null);
export const unread = signal(false);

/** Read them when a menu opens: another client can change them. */
export async function readLabels(): Promise<void> {
  try {
    const [cats, names] = await Promise.all([api<Category[]>("/api/categories"), api<string[]>("/api/tags")]);
    categories.value = cats;
    tags.value = names;
    unread.value = false;
  } catch {
    unread.value = true;
  }
}
