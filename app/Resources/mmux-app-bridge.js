// mmux app web panel bridge (harness/apps/CONTRACTS.md §12.2), injected at document start into
// every app panel (WKUserScript, main frame only). The page talks to its own app only: the Mac side
// (mmux-ffi webpanel.rs) ignores any app name the page claims and uses the panel's.
//
//   mmux.app.name / .panel / .theme            theme = CSS variable map ("mmux:theme" event on change)
//   mmux.app.request(role, topic, data, {timeout, key}) -> Promise
//   mmux.app.subscribe(pattern, cb) -> unsubscribe
//   mmux.app.status() -> Promise<{instances}>
//   mmux.app.focusPane({node, pane})
//   mmux.app.openExpose(name)
//   mmux.app.notify(title, body)
//
// Transport: webkit.messageHandlers.mmuxApp.postMessage({id, op, args}); replies
// window.__mmuxAppReply(id, ok, value); events window.__mmuxAppEvent(sub, msg).
// Errors: {code: "denied"|"timeout"|"not_found"|"relay_down"|"invalid"|"busy"|"internal", message}.
//
// f01c: every member rejects {code: "internal"} until f36 wires the transport (stub: f36).
(function () {
  "use strict";
  if (window.mmux && window.mmux.app) return;
  var notYet = function () {
    return { code: "internal", message: "not implemented (f36)" };
  };
  var reject = function () {
    return Promise.reject(notYet());
  };
  var app = {
    name: "",
    panel: "",
    theme: {},
    request: function (role, topic, data, opts) { return reject(); },
    subscribe: function (pattern, cb) { throw notYet(); },
    status: function () { return reject(); },
    focusPane: function (target) { return reject(); },
    openExpose: function (name) { return reject(); },
    notify: function (title, body) { return reject(); },
  };
  window.mmux = window.mmux || {};
  Object.defineProperty(window.mmux, "app", { value: Object.freeze(app), enumerable: true });
  window.__mmuxAppReply = function (id, ok, value) {};
  window.__mmuxAppEvent = function (sub, msg) {};
})();
