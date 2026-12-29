//! Nexus Mods' own page inside Aster: to sign in, or for a player without Premium to press the site's download
//! button. The page is shown as it is, adverts included. The `nxm://` address the button opens is caught here;
//! Aster never registers it in Windows, where it belongs to the player's mod manager.
use std::{collections::VecDeque, sync::Mutex, time::Duration};

use tauri::{webview::{NewWindowResponse, WebviewBuilder}, AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl};

use super::nexus::Grant;

pub(crate) const PANEL: &str = "nexus-mods-page";
const PROFILE: &str = "nexus-mods";
const CLOSE: &str = "https://aster.invalid/close-nexus-page";
const UNAVAILABLE: &str = "Could not open the Nexus Mods page";

/// The file the page was opened for: a link to any other is not followed.
#[derive(Clone)]
pub(super) struct Wanted { pub domain: String, pub mod_id: u64, pub file_id: u64 }

struct Session { request: String, owner: usize, closed: bool, caught: Option<Grant> }

struct State { active: Option<Session>, early_closes: VecDeque<String> }

static STATE: Mutex<State> = Mutex::new(State { active: None, early_closes: VecDeque::new() });

fn state() -> std::sync::MutexGuard<'static, State> { STATE.lock().unwrap_or_else(|error| error.into_inner()) }

#[cfg(windows)]
pub(crate) fn owns(window: windows_sys::Win32::Foundation::HWND) -> bool {
    !window.is_null() && state().active.as_ref().is_some_and(|session| session.owner == window as usize)
}

#[cfg(windows)]
pub(crate) fn cancel_for_window(window: windows_sys::Win32::Foundation::HWND) {
    if let Some(session) = state().active.as_mut().filter(|session| session.owner != 0 && session.owner == window as usize) { session.closed = true; }
}

fn allows(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    url.scheme() == "https" && url.port().is_none() && url.username().is_empty() && url.password().is_none()
        && (host == "nexusmods.com" || host.ends_with(".nexusmods.com"))
}

/// `nxm://<game>/mods/<mod>/files/<file>?key=…&expires=…`
fn grant(url: &Url, wanted: &Wanted, now: i64) -> Option<Grant> {
    if url.scheme() != "nxm" || !url.host_str()?.eq_ignore_ascii_case(&wanted.domain) { return None; }
    let path: Vec<_> = url.path_segments()?.collect();
    if path != ["mods", &wanted.mod_id.to_string(), "files", &wanted.file_id.to_string()] { return None; }
    let value = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned());
    let (key, expires) = (value("key")?, value("expires")?);
    let sound = !key.is_empty() && key.len() <= 256 && key.bytes().all(|byte| byte.is_ascii_graphic()) && expires.parse::<i64>().ok()? > now;
    sound.then_some(Grant { key, expires })
}

pub(super) fn close(request: String) {
    let mut state = state();
    if let Some(active) = state.active.as_mut().filter(|active| active.request == request) { active.closed = true; return; }
    // Closed before it was open.
    if state.early_closes.len() == 8 { state.early_closes.pop_front(); }
    state.early_closes.push_back(request);
}

/// The site's sign-in is forgotten with the account.
pub(super) fn forget() { let _ = std::fs::remove_dir_all(crate::paths::get().webview(PROFILE)); }

/// Shows the page until it is closed or its button was pressed, and gives back what the button handed over.
pub(super) async fn show(app: &AppHandle, request: String, page: Url, wanted: Option<Wanted>) -> Result<Option<Grant>, String> {
    if request.is_empty() || request.len() > 64 || !allows(&page) { return Err(UNAVAILABLE.into()); }
    let main = app.get_window("main").ok_or(UNAVAILABLE)?;
    let size = main.inner_size().map_err(|_| UNAVAILABLE)?;
    let scale = main.scale_factor().map_err(|_| UNAVAILABLE)?;
    let (width, height) = (size.width as f64 / scale, size.height as f64 / scale);
    #[cfg(windows)]
    let owner = main.hwnd().map_err(|_| UNAVAILABLE)?.0 as usize;
    #[cfg(not(windows))]
    let owner = 0;
    {
        let mut state = state();
        if let Some(index) = state.early_closes.iter().position(|early| *early == request) {
            state.early_closes.remove(index);
            return Ok(None);
        }
        if state.active.is_some() { return Err(UNAVAILABLE.into()); }
        state.active = Some(Session { request, owner, closed: false, caught: None });
    }
    struct Cleanup;
    impl Drop for Cleanup { fn drop(&mut self) { state().active = None; } }
    let _cleanup = Cleanup;
    // The button's address may come as a page of its own or in a new window.
    let catch = move |url: &Url| {
        let caught = wanted.as_ref().and_then(|wanted| grant(url, wanted, crate::model::now()));
        if let (Some(caught), Some(session)) = (caught, state().active.as_mut()) {
            session.caught = Some(caught);
            session.closed = true;
        }
    };
    let (popup, caught) = (app.clone(), catch.clone());
    let mut builder = WebviewBuilder::new(PANEL, WebviewUrl::External(page))
        .auto_resize().disable_drag_drop_handler().devtools(false)
        // A profile of its own: the player signs in to the site once, not for every file.
        .data_directory(crate::paths::get().webview(PROFILE))
        .initialization_script(crate::login_window::scrollbar_script(app))
        .initialization_script(format!("window.addEventListener('keydown',e=>{{if(e.key==='Escape'&&!e.isComposing){{e.preventDefault();location.assign('{CLOSE}')}}}},true)"))
        .on_navigation(move |url| {
            if url.as_str() == CLOSE {
                if let Some(session) = state().active.as_mut() { session.closed = true; }
                return false;
            }
            if url.scheme() == "nxm" { catch(url); return false; }
            allows(url)
        })
        .on_new_window(move |url, _| {
            if url.scheme() == "nxm" { caught(&url); }
            else if allows(&url) {
                if let Some(child) = popup.get_webview(PANEL) { tauri::async_runtime::spawn(async move { let _ = child.navigate(url); }); }
            }
            NewWindowResponse::Deny
        });
    if let Some(args) = crate::login_window::browser_args(app) { builder = builder.additional_browser_args(args); }
    // Same frame as the panel's loader (amazon-signin.css): no header above it, the hint bar under it.
    let child = main.add_child(builder, LogicalPosition::new(width * 0.04, height * 0.05), LogicalSize::new(width * 0.92, height * 0.82))
        .map_err(|_| UNAVAILABLE)?;
    let _ = child.set_focus();
    while state().active.as_ref().is_some_and(|session| !session.closed) && app.get_webview(PANEL).is_some() {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let caught = state().active.as_mut().and_then(|session| session.caught.take());
    let _ = child.close();
    if let Some(main) = app.get_webview("main") { let _ = main.set_focus(); }
    Ok(caught)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caught(url: &str) -> bool {
        let wanted = Wanted { domain: "skyrimspecialedition".into(), mod_id: 12, file_id: 34 };
        grant(&Url::parse(url).unwrap(), &wanted, 1000).is_some()
    }

    #[test]
    fn only_a_fresh_link_to_the_file_that_was_asked_for_is_taken() {
        assert!(caught("nxm://SkyrimSpecialEdition/mods/12/files/34?key=abc_-1&expires=2000&user_id=5"));
        for other in ["nxm://skyrim/mods/12/files/34?key=a&expires=2000", "nxm://skyrimspecialedition/mods/13/files/34?key=a&expires=2000",
            "nxm://skyrimspecialedition/mods/12/files/35?key=a&expires=2000", "nxm://skyrimspecialedition/mods/12/files/34?key=a&expires=900",
            "nxm://skyrimspecialedition/mods/12/files/34?expires=2000", "nxm://skyrimspecialedition/mods/12/files/34/x?key=a&expires=2000",
            "https://skyrimspecialedition/mods/12/files/34?key=a&expires=2000"] { assert!(!caught(other), "{other}"); }
    }

    #[test]
    fn the_panel_stays_on_nexus_mods() {
        for good in ["https://www.nexusmods.com/skyrim", "https://users.nexusmods.com/auth/sign_in", "https://nexusmods.com/"] {
            assert!(allows(&Url::parse(good).unwrap()), "{good}");
        }
        for bad in ["http://www.nexusmods.com/", "https://nexusmods.com.evil.example/", "https://evilnexusmods.com/", "https://a@nexusmods.com/", "https://nexusmods.com:8443/"] {
            assert!(!allows(&Url::parse(bad).unwrap()), "{bad}");
        }
    }
}
