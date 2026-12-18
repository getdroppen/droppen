//! Web view permission enforcement, wired to [`droppen_desktop_core::permission`].
//!
//! Three layers: the first on every platform, the second on macOS, the third
//! on Linux.
//!
//! 1. Tauri's cross-platform [`tauri::WebviewWindowBuilder::on_permission_request`]
//!    replaces `wry`'s default handler (which otherwise grants media capture to
//!    any origin on macOS) via [`handle_tauri_request`]. On macOS this layer is
//!    strictly fail-closed (always denies), because `wry` 0.57 discards
//!    `WKSecurityOrigin` and `WKFrameInfo` before invoking Tauri's callback and
//!    cannot distinguish main-frame requests from subframes.
//! 2. On macOS, [`install_macos_delegate`] wraps `wry`'s `WKUIDelegate` on each
//!    window's `WKWebView`, forwarding file-upload and new-window callbacks to
//!    `wry` while evaluating
//!    `webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:`
//!    with [`droppen_desktop_core::permission::decide_frame`]. If installing
//!    the delegate ever fails, requests fall through to layer 1 and are denied
//!    rather than falling back to a frame-unaware allow.
//! 3. On Linux, [`install_linux_handler`] turns WebKitGTK's media stream on
//!    (`enable-media-stream`; not `enable-webrtc`, which voice input does not
//!    need) together with a `permission-request` handler of its own, which
//!    decides media requests with [`droppen_desktop_core::permission::decide`]
//!    from the request's own flags ([`MediaRequest`], screen capture told
//!    apart) and the main frame's URL. Layer 1 leaves media requests to it
//!    ([`linux_fallback`]); if installing it fails, WebKitGTK's own default,
//!    deny, answers them, and the media stream stays off. WebKitGTK says
//!    neither which frame asks nor its origin, so frames are kept from asking
//!    instead: [`FRAME_MEDIA_GUARD`] in every frame it reaches, and the
//!    embedded apps' `<iframe allow>`, which WebKit enforces itself for the
//!    frame and every frame inside it. The latter is required: the guard
//!    replaces the calls only in the documents WebKit runs it in, and the
//!    page's own calls, applied to a frame's `MediaDevices`, reach WebKit as
//!    that frame's request. (Their responses' `Permissions-Policy` says the
//!    same to other browsers; WebKit does not enforce the header.)

use std::fmt;
use std::sync::Arc;

use droppen_desktop_core::permission::{self, Decision, Origin, PermissionKind};
use tauri::webview::{PermissionKind as TauriPermissionKind, PermissionResponse};
use tauri::{Runtime, Webview, WebviewWindow};

use crate::shell::Shell;

#[cfg(doc)]
use droppen_desktop_core::permission::MediaRequest;

/// Runs at the start of every document in every frame on Linux
/// (`frame-media-guard.js`): in any frame but the window's own page, the
/// media capture calls are replaced for good by ones that refuse with
/// `NotAllowedError`.
pub const FRAME_MEDIA_GUARD: &str = include_str!("frame-media-guard.js");

/// Formatting wrapper for an optional [`Origin`] that prints `<opaque>` when
/// absent and never logs paths, queries, or fragments.
struct OriginDisplay<'a>(Option<&'a Origin>);

impl fmt::Display for OriginDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(origin) => fmt::Display::fmt(origin, f),
            None => f.write_str("<opaque>"),
        }
    }
}

/// Translate Tauri's [`TauriPermissionKind`] into our core policy enum.
pub fn map_tauri_kind(kind: TauriPermissionKind) -> PermissionKind {
    match kind {
        TauriPermissionKind::Microphone => PermissionKind::Microphone,
        TauriPermissionKind::Camera => PermissionKind::Camera,
        TauriPermissionKind::DisplayCapture => PermissionKind::DisplayCapture,
        _ => PermissionKind::Other,
    }
}

/// Policy applied inside Tauri's `on_permission_request` callback.
///
/// When `macos_fail_closed` is `true` (macOS builds), every request is denied:
/// `wry` 0.57 strips `WKSecurityOrigin` and `WKFrameInfo` before calling Tauri,
/// so reaching this callback means the frame-aware `WKUIDelegate` guard is not
/// active and we must fail closed rather than allow without checking the frame.
pub fn decide_tauri_fallback(macos_fail_closed: bool, origin: Option<&Origin>, kind: TauriPermissionKind, port: Option<u16>) -> PermissionResponse {
    if macos_fail_closed {
        return PermissionResponse::Deny;
    }
    let mapped = map_tauri_kind(kind);
    match permission::decide(origin, mapped, port) {
        Decision::Allow => PermissionResponse::Allow,
        Decision::Deny => PermissionResponse::Deny,
    }
}

/// Policy applied inside Tauri's `on_permission_request` callback on Linux.
///
/// A microphone, camera or screen request is left to WebKitGTK
/// ([`PermissionResponse::Default`]: `wry` then lets the signal go on), where
/// the handler [`install_linux_handler`] connects decides it with the request's
/// own flags — `wry` 0.57 takes "neither audio nor video" for the screen —
/// and, should that handler be missing, WebKitGTK's default denies it. Any
/// other permission is denied here.
pub fn linux_fallback(kind: TauriPermissionKind) -> PermissionResponse {
    match kind {
        TauriPermissionKind::Microphone | TauriPermissionKind::Camera | TauriPermissionKind::DisplayCapture => PermissionResponse::Default,
        _ => PermissionResponse::Deny,
    }
}

/// Handle a Tauri [`on_permission_request`](tauri::WebviewWindowBuilder::on_permission_request)
/// callback using the web view's current URL and the shell's active port.
pub(crate) fn handle_tauri_request<R: Runtime>(webview: &Webview<R>, kind: TauriPermissionKind, port: Option<u16>) -> PermissionResponse {
    let origin = webview.url().ok().and_then(|url| Origin::from_url(&url));
    let response = if cfg!(target_os = "linux") {
        linux_fallback(kind)
    } else {
        decide_tauri_fallback(cfg!(target_os = "macos"), origin.as_ref(), kind, port)
    };
    if response == PermissionResponse::Deny {
        if cfg!(target_os = "macos") {
            log::warn!(
                "denied {kind} permission request in Tauri fallback (macOS frame-aware WKUIDelegate inactive; webview_origin={})",
                OriginDisplay(origin.as_ref())
            );
        } else {
            log::warn!("denied {kind} permission request (webview_origin={})", OriginDisplay(origin.as_ref()));
        }
    }
    response
}

/// Install the macOS `WKUIDelegate` wrapper on `window` so media-capture
/// requests are checked against the requesting frame (`isMainFrame` and
/// `frame.securityOrigin`), the top-level `WKSecurityOrigin`, and the web
/// view's URL. On non-macOS targets this is a no-op.
pub(crate) fn install_macos_delegate<R: Runtime>(window: &WebviewWindow<R>, shell: Arc<Shell>) {
    #[cfg(target_os = "macos")]
    macos::install(window, shell);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, shell);
    }
}

/// On Linux, turn the media stream on in `window`'s web view together with
/// the `permission-request` handler that decides it (see the module notes).
/// Elsewhere this is a no-op.
pub(crate) fn install_linux_handler<R: Runtime>(window: &WebviewWindow<R>, shell: Arc<Shell>) {
    #[cfg(target_os = "linux")]
    linux::install(window, shell);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (window, shell);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::Arc;

    use droppen_desktop_core::permission::{self, Decision, MediaRequest, Origin};
    use tauri::{Runtime, WebviewWindow};
    use webkit2gtk::glib::translate::ToGlibPtr;
    use webkit2gtk::glib::Cast;
    use webkit2gtk::{
        PermissionRequest, PermissionRequestExt, SettingsExt, UserMediaPermissionRequest, UserMediaPermissionRequestExt, WebView, WebViewExt,
    };

    use super::OriginDisplay;
    use crate::shell::Shell;

    pub(super) fn install<R: Runtime>(window: &WebviewWindow<R>, shell: Arc<Shell>) {
        let result = window.with_webview(move |platform| {
            let webview = platform.inner();
            let Some(settings) = WebViewExt::settings(&webview) else {
                log::warn!("no microphone in this window: its web view has no settings");
                return;
            };
            // The handler first, so the media stream is never on without it.
            webview.connect_permission_request(move |webview, request| decide(webview, request, &shell));
            settings.set_enable_media_stream(true);
            #[cfg(feature = "e2e")]
            if std::env::var_os(crate::testctl::MOCK_MEDIA_ENV).is_some_and(|value| value == "1") {
                log::warn!("mock capture devices are on ({})", crate::testctl::MOCK_MEDIA_ENV);
                settings.set_enable_mock_capture_devices(true);
            }
        });
        if let Err(error) = result {
            log::warn!("no microphone in this window: cannot install its permission handler: {error}");
        }
    }

    /// The `permission-request` signal's handler: a media request is answered
    /// here (`true`); anything else goes on to WebKitGTK's default (`false`),
    /// which `wry` has already answered through Tauri's callback.
    fn decide(webview: &WebView, request: &PermissionRequest, shell: &Shell) -> bool {
        let Some(media) = request.downcast_ref::<UserMediaPermissionRequest>() else {
            return false;
        };
        let kind = MediaRequest {
            is_for_audio: media.is_for_audio_device(),
            is_for_video: media.is_for_video_device(),
            is_for_display: is_for_display(media),
        }
        .kind();
        let origin = webview.uri().and_then(|uri| Origin::parse(uri.as_str()));
        match permission::decide(origin.as_ref(), kind, shell.port()) {
            Decision::Allow => media.allow(),
            Decision::Deny => {
                log::warn!("denied {kind:?} media request (webview_origin={})", OriginDisplay(origin.as_ref()));
                media.deny();
            }
        }
        true
    }

    /// Whether the request is for the screen, a window or a tab — which the
    /// web view crate has no wrapper for.
    fn is_for_display(request: &UserMediaPermissionRequest) -> bool {
        // SAFETY: `request` is a live WebKitUserMediaPermissionRequest,
        // borrowed for the call, which only reads it. WebKitGTK has had the
        // function since 2.34; the web view crate already needs 2.38.
        unsafe { webkit2gtk::ffi::webkit_user_media_permission_is_for_display_device(request.to_glib_none().0) != 0 }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::Arc;

    use block2::DynBlock;
    use droppen_desktop_core::permission::{self, Decision, FrameKind, FrameRequest, Origin, PermissionKind};
    use objc2::rc::Retained;
    use objc2::runtime::{NSObject, ProtocolObject};
    use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
    use objc2_foundation::{MainThreadMarker, NSArray, NSObjectProtocol, NSURL};
    use objc2_web_kit::{
        WKFrameInfo, WKMediaCaptureType, WKNavigationAction, WKOpenPanelParameters, WKPermissionDecision, WKSecurityOrigin, WKUIDelegate, WKWebView,
        WKWebViewConfiguration, WKWindowFeatures,
    };
    use tauri::{Runtime, WebviewWindow};

    use super::OriginDisplay;
    use crate::shell::Shell;

    /// Associated-object key anchoring `DroppenWebViewUIDelegate` to its
    /// `WKWebView` (`setUIDelegate:` stores only a weak reference).
    ///
    /// Note: `wry` 0.57's `InnerWebView::drop` retains the `WKWebView` once, so
    /// when a secondary window closes, this associated delegate and its
    /// `Arc<Shell>` stay retained alongside the view rather than being freed
    /// immediately.
    static UI_DELEGATE_ASSOCIATION_KEY: u8 = 0;

    struct DroppenUIDelegateIvars {
        original: Option<Retained<ProtocolObject<dyn WKUIDelegate>>>,
        shell: Arc<Shell>,
    }

    // Covers the exact three `WKUIDelegate` selectors implemented by `wry`
    // 0.57.0 (`WryWebViewUIDelegate`): `createWebView`, `runOpenPanel`, and
    // `requestMediaCapturePermission`. Upgrading `wry` requires auditing its
    // `WryWebViewUIDelegate` for any newly added selectors (enforced by
    // `tests/macos_microphone_config.rs`).
    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = DroppenUIDelegateIvars]
        struct DroppenWebViewUIDelegate;

        // SAFETY: the superclass is `NSObject`, which implements the `NSObject`
        // protocol, and this class overrides none of its methods.
        unsafe impl NSObjectProtocol for DroppenWebViewUIDelegate {}

        // SAFETY: every `WKUIDelegate` method is optional, so none is missing, and
        // WebKit calls them on the main thread, which the `MainThreadOnly` class assumes.
        unsafe impl WKUIDelegate for DroppenWebViewUIDelegate {
            // SAFETY: selector, argument and return types match objc2-web-kit's
            // `WKUIDelegate` declaration (the `Option` is WebKit's nullable return).
            // The selector is in the `none` method family, so `method_id` hands the
            // view back autoreleased, as the caller expects.
            #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
            unsafe fn webView_createWebViewWithConfiguration_forNavigationAction_windowFeatures(
                &self,
                web_view: &WKWebView,
                configuration: &WKWebViewConfiguration,
                navigation_action: &WKNavigationAction,
                window_features: &WKWindowFeatures,
            ) -> Option<Retained<WKWebView>> {
                self.create_web_view(web_view, configuration, navigation_action, window_features)
            }

            // SAFETY: selector and argument types match objc2-web-kit's `WKUIDelegate`
            // declaration. The block takes WebKit's nullable `NSArray<NSURL *> *`, so
            // the null passed below (no files chosen) is a valid argument.
            #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
            unsafe fn webView_runOpenPanelWithParameters_initiatedByFrame_completionHandler(
                &self,
                web_view: &WKWebView,
                parameters: &WKOpenPanelParameters,
                frame: &WKFrameInfo,
                completion_handler: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
            ) {
                if let Some(original) = self.ivars().original.as_ref() {
                    if original.respondsToSelector(objc2::sel!(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:)) {
                        // SAFETY: `original` responds to this optional
                        // WKUIDelegate selector and forwards the completion block.
                        unsafe {
                            original.webView_runOpenPanelWithParameters_initiatedByFrame_completionHandler(
                                web_view,
                                parameters,
                                frame,
                                completion_handler,
                            );
                        }
                        return;
                    }
                }
                completion_handler.call((std::ptr::null_mut(),));
            }

            // SAFETY: selector and argument types match objc2-web-kit's `WKUIDelegate`
            // declaration; `WKMediaCaptureType` and `WKPermissionDecision` are its
            // `NSInteger` enums.
            #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
            unsafe fn webView_requestMediaCapturePermissionForOrigin_initiatedByFrame_type_decisionHandler(
                &self,
                web_view: &WKWebView,
                origin: &WKSecurityOrigin,
                frame: &WKFrameInfo,
                capture_type: WKMediaCaptureType,
                decision_handler: &DynBlock<dyn Fn(WKPermissionDecision)>,
            ) {
                let decision = self.decide_media_capture(web_view, origin, frame, capture_type);
                decision_handler.call((decision,));
            }
        }
    );

    impl DroppenWebViewUIDelegate {
        fn new(mtm: MainThreadMarker, original: Option<Retained<ProtocolObject<dyn WKUIDelegate>>>, shell: Arc<Shell>) -> Retained<Self> {
            let this = mtm.alloc::<Self>().set_ivars(DroppenUIDelegateIvars { original, shell });
            // SAFETY: NSObject's `init` is valid on a freshly allocated subclass instance.
            unsafe { msg_send![super(this), init] }
        }

        fn create_web_view(
            &self,
            web_view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            window_features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            let original = self.ivars().original.as_ref()?;
            if !original.respondsToSelector(objc2::sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:)) {
                return None;
            }
            // SAFETY: `original` responds to this optional WKUIDelegate
            // selector and all arguments are valid objects passed by WebKit.
            unsafe {
                original.webView_createWebViewWithConfiguration_forNavigationAction_windowFeatures(
                    web_view,
                    configuration,
                    navigation_action,
                    window_features,
                )
            }
        }

        fn decide_media_capture(
            &self,
            web_view: &WKWebView,
            origin: &WKSecurityOrigin,
            frame: &WKFrameInfo,
            capture_type: WKMediaCaptureType,
        ) -> WKPermissionDecision {
            let top_origin = origin_from_wk(origin);
            // SAFETY: `frame` and `web_view` are valid WebKit objects on the main thread.
            let (is_main_frame, frame_sec_origin, webview_url) = unsafe { (frame.isMainFrame(), frame.securityOrigin(), web_view.URL()) };
            let frame_origin = origin_from_wk(&frame_sec_origin);
            let webview_origin = webview_url
                .and_then(|url| url.absoluteString())
                .and_then(|text| Origin::parse(&text.to_string()));
            let kind = map_wk_capture_type(capture_type);
            let request = FrameRequest {
                frame: if is_main_frame { FrameKind::Main } else { FrameKind::Sub },
                top_origin: top_origin.as_ref(),
                frame_origin: frame_origin.as_ref(),
                webview_origin: webview_origin.as_ref(),
                kind,
            };
            let port = self.ivars().shell.port();
            match permission::decide_frame(&request, port) {
                Decision::Allow => WKPermissionDecision::Grant,
                Decision::Deny => {
                    log::warn!(
                        "denied {:?} media capture request (main_frame={is_main_frame}, top_origin={}, frame_origin={}, webview_origin={})",
                        kind,
                        OriginDisplay(top_origin.as_ref()),
                        OriginDisplay(frame_origin.as_ref()),
                        OriginDisplay(webview_origin.as_ref()),
                    );
                    WKPermissionDecision::Deny
                }
            }
        }
    }

    fn origin_from_wk(origin: &WKSecurityOrigin) -> Option<Origin> {
        // SAFETY: `origin` is a valid WKSecurityOrigin provided by WebKit on the main thread.
        let (protocol, host, port) = unsafe { (origin.protocol(), origin.host(), origin.port()) };
        Origin::from_security_origin(&protocol.to_string(), &host.to_string(), port as i64)
    }

    fn map_wk_capture_type(capture_type: WKMediaCaptureType) -> PermissionKind {
        match capture_type {
            WKMediaCaptureType::Microphone => PermissionKind::Microphone,
            WKMediaCaptureType::Camera => PermissionKind::Camera,
            WKMediaCaptureType::CameraAndMicrophone => PermissionKind::CameraAndMicrophone,
            _ => PermissionKind::Other,
        }
    }

    pub(super) fn install<R: Runtime>(window: &WebviewWindow<R>, shell: Arc<Shell>) {
        let result = window.with_webview(move |platform| {
            let Some(mtm) = MainThreadMarker::new() else {
                log::warn!("cannot install macOS permission delegate: not on the main thread");
                return;
            };
            // SAFETY: `platform.inner()` is the window's WKWebView on the main thread.
            let Some(webview) = (unsafe { platform.inner().cast::<WKWebView>().as_ref() }) else {
                log::warn!("cannot install macOS permission delegate: null WKWebView");
                return;
            };
            let key = std::ptr::addr_of!(UI_DELEGATE_ASSOCIATION_KEY).cast();
            // SAFETY: `webview` is a live WKWebView pointer valid for the duration
            // of this main-thread closure, and `key` is the unique static address
            // owned exclusively by this module.
            let already_installed = unsafe { !objc2::ffi::objc_getAssociatedObject((webview as *const WKWebView).cast(), key).is_null() };
            if already_installed {
                return;
            }
            // SAFETY: reading the current WKUIDelegate on the main thread.
            let original = unsafe { webview.UIDelegate() };
            let delegate = DroppenWebViewUIDelegate::new(mtm, original, shell);
            let proto = ProtocolObject::from_ref(&*delegate);
            // SAFETY: `webview` is valid for this main-thread closure, `key` is
            // unique to this module, and associating `delegate` with
            // OBJC_ASSOCIATION_RETAIN_NONATOMIC retains it before assigning the
            // weak `UIDelegate` slot.
            unsafe {
                objc2::ffi::objc_setAssociatedObject(
                    (webview as *const WKWebView).cast_mut().cast(),
                    key,
                    Retained::as_ptr(&delegate).cast_mut().cast(),
                    objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
                );
                webview.setUIDelegate(Some(proto));
            }
        });
        if let Err(error) = result {
            log::warn!("cannot install macOS permission delegate: {error}");
        }
    }
}
