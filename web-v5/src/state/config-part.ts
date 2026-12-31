import { computed, type ReadonlySignal, type Signal, signal } from "@preact/signals";
import type { Key } from "../i18n";

/** What fields say, as typed. */
export type Form = Readonly<Record<string, string | boolean>>;
export type Wrong = ReadonlyMap<string, Key>;

/** Settings with a route of their own, saved with the others by the bar of Config. */
export interface ConfigPart {
  /** Its name is `set.<id>`. */
  id: string;
  /** What is typed and not saved. */
  draft: Signal<Form>;
  saved: ReadonlySignal<Form>;
  form: ReadonlySignal<Form>;
  /** The fields a save would change. */
  changes: ReadonlySignal<readonly string[]>;
  /** One of them waits for a restart. */
  later: ReadonlySignal<boolean>;
  /** Empty while nothing is changed: what is in the file is in use. */
  wrong: ReadonlySignal<Wrong>;
  set: (field: string, value: string | boolean) => void;
  save: () => Promise<void>;
}

/** Keeps the answer of the last one asked, when an older one comes after it. */
export function newest() {
  let turn = 0;
  return async <T>(answer: Promise<T>, use: (value: T) => void): Promise<void> => {
    const mine = ++turn;
    const value = await answer;
    if (mine === turn) use(value);
  };
}

export function configPart(of: {
  id: string;
  saved: () => Form;
  /** Whether a field says anything with the others as they are. */
  counts?: (field: string, form: Form) => boolean;
  later: (field: string) => boolean;
  wrongIn: (form: Form) => Wrong;
  save: (form: Form, changed: readonly string[]) => Promise<void>;
}): ConfigPart {
  const saved = computed(of.saved);
  const draft = signal<Form>({});
  const form = computed<Form>(() => ({ ...saved.value, ...draft.value }));
  const changes = computed(() => Object.keys(draft.value).filter((field) => draft.value[field] !== saved.value[field] && (of.counts?.(field, form.value) ?? true)));
  return {
    id: of.id,
    draft,
    saved,
    form,
    changes,
    later: computed(() => changes.value.some(of.later)),
    wrong: computed(() => (changes.value.length ? of.wrongIn(form.value) : new Map())),
    set: (field, value) => void (draft.value = { ...draft.value, [field]: value }),
    save: async () => {
      const sent = draft.value;
      await of.save(form.value, changes.value);
      // What was typed since stays.
      draft.value = Object.fromEntries(Object.entries(draft.value).filter(([field, value]) => sent[field] !== value));
    },
  };
}
