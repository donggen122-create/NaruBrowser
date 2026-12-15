// These page scripts are still classic scripts. The CommonJS entry supplies
// lazy loaders for tests that exercise views outside an extension page.
let loaders = {};

function setLegacyLoaders(legacyLoaders) {
  loaders = legacyLoaders;
}

const composerToolsApi = () => globalThis.NaruComposerTools || loaders.composerTools?.() || null;
const iconsApi = () => globalThis.NaruIcons || loaders.icons?.() || null;
const sessionAttachApi = () => globalThis.NaruSessionAttach || loaders.sessionAttach?.() || null;
const sessionCardsApi = () => globalThis.NaruSessionCards || loaders.sessionCards?.() || null;
const sessionViewApi = () => globalThis.NaruSessionView || loaders.sessionView?.() || null;

export { composerToolsApi, iconsApi, sessionAttachApi, sessionCardsApi, sessionViewApi, setLegacyLoaders };
