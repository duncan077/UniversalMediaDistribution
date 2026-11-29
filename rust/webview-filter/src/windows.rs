use webview2_com::{
    take_pwstr, Microsoft::Web::WebView2::Win32::*, WebResourceRequestedEventHandler,
};
use windows_core::{w, Interface, PWSTR};

fn resource_type(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    match context {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_TEXT_TRACK => {
            "media"
        }
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "subdocument",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST => "xmlhttprequest",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => "websocket",
        _ => "other",
    }
}

/// Installs an observer on a WebView2 controller's UI thread before navigation.
pub fn install(
    core: &ICoreWebView2,
    environment: &ICoreWebView2Environment,
    blocked: impl Fn(&str, &str, &str, &str) -> bool + 'static,
) -> windows_core::Result<()> {
    unsafe {
        if let Ok(all_frames) = core.cast::<ICoreWebView2_22>() {
            all_frames.AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        } else {
            core.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        }
        let refuse = environment.CreateWebResourceResponse(
            None,
            403,
            w!("Blocked"),
            w!("Cache-Control: no-store"),
        )?;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let req = args.Request()?;
                let mut ptr = PWSTR::null();
                req.Uri(&mut ptr)?;
                let address = take_pwstr(ptr);
                let mut method = PWSTR::null();
                req.Method(&mut method)?;
                let method = take_pwstr(method);
                let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER;
                args.ResourceContext(&mut context)?;
                let mut referer = PWSTR::null();
                if let Ok(headers) = req.Headers() {
                    let _ = headers.GetHeader(w!("Referer"), &mut referer);
                }
                let referer = take_pwstr(referer);
                if blocked(&address, &referer, resource_type(context), &method) {
                    args.SetResponse(&refuse)?;
                }
                Ok(())
            })),
            &mut 0,
        )?;
    }
    Ok(())
}
