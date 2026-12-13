//! Web view permission enforcement, wired to [`droppen_desktop_core::permission`].
//!
//! Two layers work together:
//!
//! 1. Tauri's cross-platform [`tauri::WebviewWindowBuilder::on_permission_request`]
//!    replaces `wry`'s default handler (which otherwise grants media capture to
//!    any origin on macOS) and checks the web view's current URL origin and
//!    permission kind via [`handle_tauri_request`].
//! 2. On macOS, `wry` 0.57 discards WebKit's `WKSecurityOrigin` and
//!    `WKFrameInfo` before invoking Tauri's callback, so Tauri's handler alone
//!    cannot distinguish a main-frame request from an external or embedded
//!    subframe inside the page. [`install_macos_delegate`] wraps `wry`'s
//!    `WKUIDelegate` on each window's `WKWebView`, forwarding file-upload and
//!    new-window callbacks to `wry` while evaluating
//!    `webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:`
//!    with [`droppen_desktop_core::permission::decide_frame`].

use std::sync::Arc;

use droppen_desktop_core::permission::{self, Decision, Origin, PermissionKind};
use tauri::webview::{PermissionKind as TauriPermissionKind, PermissionResponse};
use tauri::{Runtime, Webview, WebviewWindow};

use crate::shell::Shell;

/// Translate Tauri's [`TauriPermissionKind`] into our core policy enum.
pub fn map_tauri_kind(kind: TauriPermissionKind) -> PermissionKind {
    match kind {
        TauriPermissionKind::Microphone => PermissionKind::Microphone,
        TauriPermissionKind::Camera => PermissionKind::Camera,
        TauriPermissionKind::DisplayCapture => PermissionKind::DisplayCapture,
        _ => PermissionKind::Other,
    }
}

/// Handle a Tauri [`on_permission_request`](tauri::WebviewWindowBuilder::on_permission_request)
/// callback using the web view's current URL and the shell's active port.
pub fn handle_tauri_request<R: Runtime>(webview: &Webview<R>, kind: TauriPermissionKind, port: Option<u16>) -> PermissionResponse {
    let origin = webview.url().ok().and_then(|url| Origin::from_url(&url));
    let mapped = map_tauri_kind(kind);
    match permission::decide(origin.as_ref(), mapped, port) {
        Decision::Allow => PermissionResponse::Allow,
        Decision::Deny => {
            log::warn!(
                "denied {kind} permission request (webview_origin={})",
                origin.as_ref().map_or_else(|| "<opaque>".to_string(), ToString::to_string)
            );
            PermissionResponse::Deny
        }
    }
}

/// Install the macOS `WKUIDelegate` wrapper on `window` so media-capture
/// requests are checked against the requesting frame (`isMainFrame` and
/// `frame.securityOrigin`), the top-level `WKSecurityOrigin`, and the web
/// view's URL. On non-macOS targets this is a no-op.
pub fn install_macos_delegate<R: Runtime>(window: &WebviewWindow<R>, shell: Arc<Shell>) {
    #[cfg(target_os = "macos")]
    macos::install(window, shell);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, shell);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::Arc;

    use block2::DynBlock;
    use droppen_desktop_core::permission::{self, Decision, Origin, PermissionKind};
    use objc2::rc::Retained;
    use objc2::runtime::{NSObject, ProtocolObject};
    use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
    use objc2_foundation::{MainThreadMarker, NSArray, NSObjectProtocol, NSURL};
    use objc2_web_kit::{
        WKFrameInfo, WKMediaCaptureType, WKNavigationAction, WKOpenPanelParameters, WKPermissionDecision, WKSecurityOrigin, WKUIDelegate, WKWebView,
        WKWebViewConfiguration, WKWindowFeatures,
    };
    use tauri::{Runtime, WebviewWindow};

    use crate::shell::Shell;

    /// Associated-object key anchoring our `DroppenWebViewUIDelegate` to its
    /// `WKWebView` so it lives for the view's lifetime (`setUIDelegate:` keeps
    /// only a weak reference) and is released automatically when the view is
    /// deallocated.
    static UI_DELEGATE_ASSOCIATION_KEY: u8 = 0;

    struct DroppenUIDelegateIvars {
        original: Option<Retained<ProtocolObject<dyn WKUIDelegate>>>,
        shell: Arc<Shell>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = DroppenUIDelegateIvars]
        struct DroppenWebViewUIDelegate;

        unsafe impl NSObjectProtocol for DroppenWebViewUIDelegate {}

        unsafe impl WKUIDelegate for DroppenWebViewUIDelegate {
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
            let port = self.ivars().shell.port();
            match permission::decide_frame(
                is_main_frame,
                top_origin.as_ref(),
                frame_origin.as_ref(),
                webview_origin.as_ref(),
                kind,
                port,
            ) {
                Decision::Allow => WKPermissionDecision::Grant,
                Decision::Deny => {
                    log::warn!(
                        "denied {:?} media capture request (main_frame={is_main_frame}, top_origin={}, frame_origin={}, webview_origin={})",
                        kind,
                        top_origin.as_ref().map_or_else(|| "<opaque>".to_string(), ToString::to_string),
                        frame_origin.as_ref().map_or_else(|| "<opaque>".to_string(), ToString::to_string),
                        webview_origin.as_ref().map_or_else(|| "<opaque>".to_string(), ToString::to_string),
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
            // SAFETY: reading an associated object on a live Objective-C object is safe.
            let already_installed = unsafe { !objc2::ffi::objc_getAssociatedObject((webview as *const WKWebView).cast(), key).is_null() };
            if already_installed {
                return;
            }
            // SAFETY: reading the current WKUIDelegate on the main thread.
            let original = unsafe { webview.UIDelegate() };
            let delegate = DroppenWebViewUIDelegate::new(mtm, original, shell);
            let proto = ProtocolObject::from_ref(&*delegate);
            // SAFETY: associating `delegate` with `webview` retains it for the
            // view's lifetime before assigning it to the weak `UIDelegate` slot.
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
