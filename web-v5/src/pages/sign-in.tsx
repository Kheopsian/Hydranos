import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { ApiError, keepKey, open } from "../api/client";
import { languageFailed, t } from "../i18n";
import { Button } from "../ui/button";
import { Field } from "../ui/field";
import logo from "../ui/logo.svg";

export function Door({ children, note }: { children: ComponentChildren; note?: string }) {
  return (
    <main class="flex min-h-dvh flex-col items-center justify-center gap-7 px-4 py-8">
      <div class="flex flex-col items-center gap-3">
        <img src={logo} alt="" class="size-20 object-contain" />
        <h1 class="text-[2rem] leading-10 font-bold">{t("app.name")}</h1>
      </div>
      <div class="w-full max-w-105 rounded-2xl border border-line bg-surface p-7">{children}</div>
      {note && <p class="max-w-105 text-center text-[0.8125rem] text-muted">{note}</p>}
      <p role="status" class="text-center text-[0.8125rem] text-bad empty:hidden">
        {languageFailed.value && t("language.failed")}
      </p>
    </main>
  );
}

export function explain(e: unknown, setup: boolean): string {
  if (!(e instanceof ApiError)) return t("sign_in.unreachable");
  // Setup's refusals say what is wrong with the code or the name.
  if (setup) return (e.status < 500 && e.reason) || t("sign_in.failed");
  if (e.status === 401) return t("sign_in.refused");
  if (e.status === 429 && e.retryAfter) return t("sign_in.blocked", { count: e.retryAfter });
  return t("sign_in.failed");
}

/** Sign in, or create the account on an instance that has none. */
export function SignIn({ setup, onDone }: { setup: boolean; onDone: () => void }) {
  const username = useSignal("admin");
  const password = useSignal("");
  const confirm = useSignal("");
  const code = useSignal("");
  const stay = useSignal(true);
  const busy = useSignal(false);
  const problem = useSignal("");

  const submit = async (event: Event) => {
    event.preventDefault();
    problem.value = "";
    if (setup && password.value.length < 8) problem.value = t("setup.too_short");
    else if (setup && password.value !== confirm.value) problem.value = t("setup.mismatch");
    if (problem.value || busy.value) return;
    busy.value = true;
    try {
      const account = { username: username.value, password: password.value };
      const { api_key } = await (setup
        ? open<{ api_key: string }>("/api/setup", { ...account, setup_code: code.value.trim() })
        : open<{ api_key: string }>("/api/login", account));
      keepKey(api_key, stay.value);
      onDone();
    } catch (e) {
      problem.value = explain(e, setup);
    } finally {
      busy.value = false;
    }
  };

  return (
    <Door note={setup ? undefined : t("sign_in.forgot")}>
      <form onSubmit={submit} class="flex flex-col gap-4">
        {setup && (
          <div>
            <h2 class="text-base font-semibold">{t("setup.title")}</h2>
            <p class="mt-1 text-muted">{t("setup.intro")}</p>
          </div>
        )}
        {setup && (
          <Field
            label={t("setup.code")}
            value={code.value}
            onInput={(v) => (code.value = v)}
            autocomplete="one-time-code"
            autofocus
          />
        )}
        <Field
          label={t("sign_in.username")}
          value={username.value}
          onInput={(v) => (username.value = v)}
          autocomplete="username"
        />
        <Field
          label={t("sign_in.password")}
          value={password.value}
          onInput={(v) => (password.value = v)}
          autocomplete={setup ? "new-password" : "current-password"}
          secret
          autofocus={!setup}
        />
        {setup && (
          <Field
            label={t("setup.confirm")}
            value={confirm.value}
            onInput={(v) => (confirm.value = v)}
            autocomplete="new-password"
            secret
          />
        )}
        <p role="alert" class="text-bad empty:hidden">
          {problem.value}
        </p>
        <Button type="submit" disabled={busy.value}>
          {t(setup ? "setup.submit" : "sign_in.submit")}
        </Button>
        <label class="flex cursor-pointer items-center gap-2.5">
          <input
            type="checkbox"
            checked={stay.value}
            onChange={(e) => (stay.value = e.currentTarget.checked)}
            class="size-4.5 accent-accent"
          />
          {t("sign_in.stay")}
        </label>
      </form>
    </Door>
  );
}
