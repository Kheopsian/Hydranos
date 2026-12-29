import { render } from "preact";
import { App } from "./app";
import { followLanguage } from "./i18n";
import "./styles.css";
import { followTheme } from "./theme";

followTheme();
await followLanguage();

const root = document.getElementById("app");
if (root) render(<App />, root);
