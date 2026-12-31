import { useSignal } from "@preact/signals";
import { language, languageFrom, languages, t } from "../../i18n";
import { save, settings } from "../../state/settings";
import { theme, themes } from "../../theme";
import { isPrivate, setPrivate } from "../../state/private";
import { Select } from "../../ui/select";
import { Switch } from "../../ui/switch";
import { Section } from "./section";

export function Interface() {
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
    <Section id="interface" title={t("config.interface")} note={t("config.interface_note")}>
      <Select label={t("config.theme")} value={theme.value} options={themes} onChange={(v) => change("theme", v)} />
      <Select
        label={t("config.language")}
        // The choice, even when its texts did not load.
        value={languageFrom(settings.value.language, language.value)}
        options={languages}
        onChange={(v) => change("language", v)}
      />
      <Switch label={t("private.name")} hint={t("private.hint")} on={isPrivate.value} onChange={(on) => void setPrivate(on)} />
      <p role="alert" class="text-bad empty:hidden">
        {refused.value.length > 0 && t("config.not_saved")}
      </p>
    </Section>
  );
}
