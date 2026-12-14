// Runs at the start of every document in every frame of the app's windows on
// Linux (`window.rs`, `initialization_script_for_all_frames`), before any of
// the document's own scripts. In a frame — any document but the window's own
// page — the calls that open a microphone, a camera or the screen, and the
// one that lists them, are replaced for good by ones that refuse.
//
// Why: WebKitGTK asks the app about a microphone without saying which frame
// wants it, so the app can only answer by the page's address
// (`permission.rs`), and a frame from the app's own server — an embedded app
// under /embed/ — would get the answer meant for the page.
//
// Not enough alone. It replaces the calls only in the documents WebKit runs
// it in (WebKitGTK's settings leave out a frame's initial empty document),
// and the window's own page keeps the real ones: called on a frame's
// MediaDevices, they reach WebKit as that frame's request, past this script.
// What holds there is the `allow="microphone 'none'; camera 'none';
// display-capture 'none'"` on the embedded app's <iframe>
// (web/src/features/apps/app-frames.tsx), which WebKit enforces itself for
// that frame and every frame inside it: required, not a second opinion. Any
// other frame of our origin that runs content we did not write needs the
// same. (The embedded app's responses also carry a Permissions-Policy header
// saying so; WebKit does not enforce that header, other browsers do.)
(function () {
  "use strict";
  if (window === window.top) return;

  function refusal() {
    return new DOMException("Media capture is not allowed in a frame", "NotAllowedError");
  }
  function refuse() {
    return Promise.reject(refusal());
  }
  // navigator.getUserMedia(constraints, onSuccess, onError), where there is one.
  function refuseLegacy(constraints, onSuccess, onError) {
    if (typeof onError === "function") {
      var error = refusal();
      setTimeout(function () {
        onError(error);
      }, 0);
    }
  }
  function seal(target, name, value, always) {
    if (!target || (!always && !(name in target))) return;
    try {
      Object.defineProperty(target, name, { value: value, writable: false, configurable: false, enumerable: true });
    } catch (e) {
      // Already sealed (this script ran twice in one document): leave it.
    }
  }

  var media = window.MediaDevices && window.MediaDevices.prototype;
  seal(media, "getUserMedia", refuse, true);
  seal(media, "getDisplayMedia", refuse, true);
  seal(media, "enumerateDevices", refuse, true);
  var navigatorPrototype = window.Navigator && window.Navigator.prototype;
  seal(navigatorPrototype, "getUserMedia", refuseLegacy, false);
  seal(navigatorPrototype, "webkitGetUserMedia", refuseLegacy, false);
})();
