use std::path::Path;
use tauri::WebviewWindow;
use url::Url;

#[cfg(windows)]
pub async fn attach(
    window: &WebviewWindow,
    provider: &Url,
    _data_dir: &Path,
) -> Result<(), String> {
    let (send, recv) = tokio::sync::oneshot::channel();
    let provider = provider.clone();
    window
        .with_webview(move |view| {
            let result = unsafe { view.controller().CoreWebView2() }.and_then(|core| {
                umd_webview_filter::windows::install(
                    &core,
                    &view.environment(),
                    move |url, referer, kind, method| {
                        let source = if referer.is_empty() {
                            provider.as_str()
                        } else {
                            referer
                        };
                        umd_webview_filter::basic_blocked(url, source, kind, method)
                    },
                )
            });
            let _ = send.send(result.map_err(|e| e.to_string()));
        })
        .map_err(|e| e.to_string())?;
    recv.await.map_err(|e| e.to_string())?
}

#[cfg(target_os = "linux")]
pub async fn attach(
    window: &WebviewWindow,
    _provider: &Url,
    data_dir: &Path,
) -> Result<(), String> {
    use std::sync::LazyLock;
    use webkit2gtk::WebViewExt;

    static SETUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static RULES: LazyLock<String> =
        LazyLock::new(|| umd_webview_filter::linux::network_rules(&[]));

    // Parallel windows share the compiled WebKit filter on disk.
    let _setup = SETUP.lock().await;
    let cache = data_dir.join("ad-filter");
    tokio::fs::create_dir_all(&cache)
        .await
        .map_err(|e| e.to_string())?;
    let rules = RULES.clone();
    let (send, recv) = tokio::sync::oneshot::channel();
    window
        .with_webview(move |view| {
            let manager = view.inner().user_content_manager();
            gtk::glib::MainContext::default().spawn_local(async move {
                let result = match manager {
                    Some(manager) => {
                        umd_webview_filter::linux::install(&manager, &cache, c"umd-crawler", rules)
                            .await
                    }
                    None => Err("El WebView no tiene un gestor de contenido.".into()),
                };
                let _ = send.send(result);
            });
        })
        .map_err(|e| e.to_string())?;
    recv.await.map_err(|e| e.to_string())?
}

#[cfg(not(any(windows, target_os = "linux")))]
pub async fn attach(
    _window: &WebviewWindow,
    _provider: &Url,
    _data_dir: &Path,
) -> Result<(), String> {
    Ok(())
}
