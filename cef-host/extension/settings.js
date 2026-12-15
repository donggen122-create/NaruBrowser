import "./settings-catalog.js";
import "./settings-ui.js";
import * as settingsWork from "./settings-work.js";

globalThis.NaruPages.boot("settings", { settingsWork });
