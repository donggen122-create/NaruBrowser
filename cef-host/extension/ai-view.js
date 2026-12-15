// CommonJS entry for the extension's Node contract tests.
const { setLegacyLoaders } = require("./ai/legacy.js");

setLegacyLoaders({
  composerTools: () => require("./composer-tools.js"),
  icons: () => require("./ui-icons.js"),
  sessionAttach: () => require("./session-attach.js"),
  sessionCards: () => require("./session-cards.js"),
  sessionView: () => require("./session-view.js"),
});

module.exports = require("./ai/index.js").default;
