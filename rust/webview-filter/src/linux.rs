use crate::NETWORK_SEED as SEED;
use adblock::lists::{FilterSet, ParseOptions, RuleTypes};
use gtk::{gio, glib, glib::translate::*};
use std::{
    ffi::{c_void, CStr, CString},
    path::Path,
    ptr,
};
use webkit2gtk::{ffi, UserContentManager};

pub fn network_rules(lists: &[String]) -> String {
    let mut set = FilterSet::new(true);
    for text in std::iter::once(SEED).chain(lists.iter().map(String::as_str)) {
        set.add_filter_list(
            text.to_owned(),
            ParseOptions {
                rule_types: RuleTypes::NetworkOnly,
                ..Default::default()
            },
        );
    }
    let (rules, _) = set
        .into_content_blocking()
        .expect("debug FilterSet retains original rules");
    serde_json::to_string(&rules).expect("WebKit network rules serialize")
}

type Compilation = (
    UserContentManager,
    tokio::sync::oneshot::Sender<Result<(), String>>,
);
// The high-level GTK bindings omit WebKitUserContentFilterStore. WebKit retains
// its async arguments until completion on the GTK main context.
pub async fn install(
    manager: &UserContentManager,
    root: &Path,
    name: &CStr,
    rules: String,
) -> Result<(), String> {
    unsafe extern "C" fn finished(
        object: *mut glib::gobject_ffi::GObject,
        result: *mut gio::ffi::GAsyncResult,
        data: *mut c_void,
    ) {
        let (manager, send) = *Box::from_raw(data.cast::<Compilation>());
        let mut error = ptr::null_mut();
        let filter =
            ffi::webkit_user_content_filter_store_save_finish(object.cast(), result, &mut error);
        let outcome = if filter.is_null() {
            Err(if error.is_null() {
                "No se pudo preparar el filtro web.".into()
            } else {
                glib::Error::from_glib_full(error).to_string()
            })
        } else {
            ffi::webkit_user_content_manager_add_filter(manager.to_glib_none().0, filter);
            ffi::webkit_user_content_filter_unref(filter);
            Ok(())
        };
        let _ = send.send(outcome);
    }
    let (send, recv) = tokio::sync::oneshot::channel();
    let path = CString::new(root.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let bytes = glib::Bytes::from_owned(rules.into_bytes());
    unsafe {
        let store = ffi::webkit_user_content_filter_store_new(path.as_ptr());
        if store.is_null() {
            return Err("No se pudo abrir el filtro web.".into());
        }
        let state = Box::new((manager.clone(), send));
        ffi::webkit_user_content_filter_store_save(
            store,
            name.as_ptr(),
            bytes.to_glib_none().0,
            ptr::null_mut(),
            Some(finished),
            Box::into_raw(state).cast(),
        );
        glib::gobject_ffi::g_object_unref(store.cast());
    }
    recv.await.map_err(|e| e.to_string())?
}
