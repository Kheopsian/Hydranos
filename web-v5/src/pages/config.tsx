import { useSignal } from "@preact/signals";
import { language, languages, t } from "../i18n";
import { save } from "../state/settings";
import { theme, themes } from "../theme";
import { Card, CardTitle } from "../ui/card";
import { Select } from "../ui/select";

export function Config() {
  const refused = useSignal(false);
  const change = async (name: string, value: string) => {
    refused.value = false;
    try {
      await save(name, value);
    } catch {
      refused.value = true;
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
          value={language.value}
          options={languages}
          onChange={(v) => change("language", v)}
        />
        <p role="alert" class="text-bad empty:hidden">
          {refused.value && t("config.not_saved")}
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
