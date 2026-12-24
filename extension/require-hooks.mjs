// `background.js` 는 MV3 서비스 워커 스크립트라 Node 로 그대로 require 할 수 없다.
// 테스트에서만 `chrome.*` API 를 최소 스텁으로 바꿔 import 한다.
const noop = () => {};
const noopEvent = { addListener: noop, removeListener: noop };

globalThis.chrome = {
  runtime: {
    id: "daldnechcmdcfdblgjdifhpiiepofeaa",
    connectNative: () => ({
      postMessage: noop,
      onMessage: noopEvent,
      onDisconnect: noopEvent,
    }),
    onMessage: noopEvent,
    onInstalled: noopEvent,
    onStartup: noopEvent,
  },
  scripting: { insertCSS: noop, executeScript: noop },
  webRequest: { onBeforeRequest: noopEvent },
  tabs: {
    onRemoved: noopEvent,
    onUpdated: noopEvent,
    query: async () => [],
    create: async () => ({ id: 1 }),
    remove: async () => {},
    sendMessage: async () => ({}),
    update: async () => {},
    reload: async () => {},
  },
  windows: { update: async () => {} },
  contextMenus: { removeAll: noop, create: noop, onClicked: noopEvent },
  commands: { onCommand: noopEvent },
};
