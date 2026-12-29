import { render } from "preact";
import { App } from "./app";
import { loadLanguage, startLanguage } from "./i18n";
import "./styles.css";
import { applyTheme, themeFrom } from "./theme";

// v4's names, so that a browser opens v5 in the theme and language it last saw.
applyTheme(themeFrom(localStorage.getItem("hydra_theme")));
const wanted = startLanguage(localStorage.getItem("hydra_lang"), navigator.languages);
// A language file that does not load leaves the page in English.
await loadLanguage(wanted).catch(() => loadLanguage("en"));

const root = document.getElementById("app");
if (root) render(<App />, root);
