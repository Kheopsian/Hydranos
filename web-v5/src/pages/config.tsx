import { useSignal } from "@preact/signals";
import { language, languageFrom, languages, t } from "../i18n";
import { save, settings } from "../state/settings";
import { theme, themes } from "../theme";
import { Card, CardTitle } from "../ui/card";
import { Select } from "../ui/select";

export function Config() {
  /** The settings whose last choice was not saved. */
  const refused = useSignal<readonly string[]>([]);
  const change = async (name: string, value: string) => {
    refused.value = refused.value.filter((n) => n !== name);
    try {
      await save(name, value);
    } catch {
      refused.value = [...refused.value, name];
    }
  };
  return (
    <div class="flex max-w-2xl flex-col gap-4">
      <Card>
        <CardTitle>{t("config.interface")}</CardTitle>
        <p class="mb-2 text-muted">{t("config.interface_note")}</p>
        <Select
          label={t("config.theme")}
          value={theme.value}
          options={themes}
          onChange={(v) => change("theme", v)}
        />
        <Select
          label={t("config.language")}
          // The choice, even when its texts did not load.
          value={languageFrom(settings.value.language, language.value)}
          options={languages}
          onChange={(v) => change("language", v)}
        />
        <p role="alert" class="text-bad empty:hidden">
          {refused.value.length > 0 && t("config.not_saved")}
        </p>
      </Card>
      <p class="text-muted">
        {t("config.rest")}{" "}
        <a href="../#config" class="font-semibold text-accent hover:underline">
          {t("config.rest_open")}
        </a>
      </p>
    </div>
  );
}
