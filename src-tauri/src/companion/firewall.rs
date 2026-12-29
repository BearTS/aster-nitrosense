//! The one opening in Windows Firewall: this program, this port, private networks, and only the addresses next door.

use std::net::Ipv4Addr;

pub(super) const DECLINED: &str = "Windows needs your permission for this change. Nothing was changed.";
#[cfg(windows)]
const FAILED: &str = "Windows could not apply this change.";
pub(super) const FLAG: &str = "--companion-firewall";

/// Who may reach the port. Tailscale's addresses are not a local subnet to Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach { Home, Vpn }

impl Reach {
    pub fn of(address: Ipv4Addr) -> Self { if super::server::vpn(address) { Self::Vpn } else { Self::Home } }

    fn word(self) -> &'static str { match self { Self::Home => "home", Self::Vpn => "vpn" } }

    fn from_word(word: &str) -> Option<Self> { [Self::Home, Self::Vpn].into_iter().find(|reach| reach.word() == word) }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn remote(self) -> &'static str { match self { Self::Home => "LocalSubnet", Self::Vpn => "100.64.0.0/10" } }

    /// Windows writes a range back with its mask spelled out.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn matches(self, remote: &str) -> bool {
        match self { Self::Home => remote.eq_ignore_ascii_case("LocalSubnet"), Self::Vpn => matches!(remote, "100.64.0.0/10" | "100.64.0.0/255.192.0.0") }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change { Open(Reach), Close }

impl Change {
    fn words(self) -> [&'static str; 2] { match self { Self::Open(reach) => ["open", reach.word()], Self::Close => ["close", "all"] } }

    /// An elevated process trusts nothing it is given: only these words exist.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn parse(arguments: &[String]) -> Option<Self> {
        match arguments {
            [open, reach] if open == "open" => Reach::from_word(reach).map(Self::Open),
            [close, all] if close == "close" && all == "all" => Some(Self::Close),
            _ => None,
        }
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use windows::core::BSTR;
    use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
    use windows::Win32::NetworkManagement::WindowsFirewall::{
        INetFwPolicy2, INetFwRule, INetFwRules, NetFwPolicy2, NetFwRule, NET_FW_ACTION_ALLOW, NET_FW_IP_PROTOCOL_TCP, NET_FW_PROFILE2_PRIVATE,
        NET_FW_RULE_DIR_IN,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

    const NAME: &str = "Aster phone companion";

    struct Com;
    impl Drop for Com { fn drop(&mut self) { unsafe { CoUninitialize() } } }

    fn rules<T>(work: impl FnOnce(&INetFwRules) -> windows::core::Result<T>) -> windows::core::Result<T> {
        unsafe {
            // A pool thread another part of Aster set up its own way refuses this, and works all the same.
            let _com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok().then_some(Com);
            let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
            work(&policy.Rules()?)
        }
    }

    fn program() -> Option<String> { Some(std::env::current_exe().ok()?.to_string_lossy().into_owned()) }

    pub fn present() -> bool { rules(|rules| unsafe { rules.Item(&BSTR::from(NAME)) }.map(|_| ())).is_ok() }

    /// The rule as Aster writes it, still switched on. Anything changed about it means asking again.
    pub fn open(reach: Reach) -> bool {
        let Some(program) = program() else { return false };
        rules(|rules| unsafe {
            let rule = rules.Item(&BSTR::from(NAME))?;
            Ok(rule.Enabled()? == VARIANT_TRUE && rule.Action()? == NET_FW_ACTION_ALLOW && rule.Direction()? == NET_FW_RULE_DIR_IN
                && rule.ApplicationName()?.to_string().eq_ignore_ascii_case(&program) && rule.Protocol()? == NET_FW_IP_PROTOCOL_TCP.0
                && rule.LocalPorts()?.to_string() == super::super::server::PORT.to_string() && rule.Profiles()? == NET_FW_PROFILE2_PRIVATE.0
                && reach.matches(&rule.RemoteAddresses()?.to_string()))
        }).unwrap_or(false)
    }

    /// Needs administrator rights.
    pub fn apply(change: Change) -> bool {
        let Some(program) = program() else { return false };
        let done = rules(|rules| unsafe {
            // Rules can share a name: every one goes, so a second one never stays behind.
            for _ in 0..8 {
                if rules.Item(&BSTR::from(NAME)).is_err() { break; }
                rules.Remove(&BSTR::from(NAME))?;
            }
            let Change::Open(reach) = change else { return Ok(()) };
            let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
            rule.SetName(&BSTR::from(NAME))?;
            rule.SetDescription(&BSTR::from("Lets paired phones on this network reach Aster. Turning the phone companion off removes it."))?;
            rule.SetApplicationName(&BSTR::from(program))?;
            // The ports can only be set once the protocol is.
            rule.SetProtocol(NET_FW_IP_PROTOCOL_TCP.0)?;
            rule.SetLocalPorts(&BSTR::from(super::super::server::PORT.to_string()))?;
            rule.SetRemoteAddresses(&BSTR::from(reach.remote()))?;
            rule.SetProfiles(NET_FW_PROFILE2_PRIVATE.0)?;
            rule.SetDirection(NET_FW_RULE_DIR_IN)?;
            rule.SetEdgeTraversal(VARIANT_FALSE)?;
            rule.SetAction(NET_FW_ACTION_ALLOW)?;
            rule.SetEnabled(VARIANT_TRUE)?;
            rules.Add(&rule)
        });
        done.is_ok()
    }

    /// Starts Aster once more as administrator for this one change; Windows asks the person first.
    pub fn elevate(change: Change) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
        use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
        let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
        let (file, verb, line) = (wide(&program().ok_or(FAILED)?), wide("runas"), wide(&format!("{FLAG} {}", change.words().join(" "))));
        unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = line.as_ptr();
            if ShellExecuteExW(&mut info) == 0 { return Err(if GetLastError() == ERROR_CANCELLED { DECLINED } else { FAILED }.into()); }
            if info.hProcess.is_null() { return Err(FAILED.into()); }
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 1;
            let read = GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
            if read != 0 && code == 0 { Ok(()) } else { Err(FAILED.into()) }
        }
    }
}

/// Whether the rule lets phones in at this address.
pub(super) fn open(reach: Reach) -> bool {
    #[cfg(windows)]
    { native::open(reach) }
    #[cfg(not(windows))]
    { let _ = reach; true }
}

pub(super) fn present() -> bool {
    #[cfg(windows)]
    { native::present() }
    #[cfg(not(windows))]
    { false }
}

/// Waits for the person's answer to Windows' question: never on the window's own thread.
pub(super) fn change(change: Change) -> Result<(), String> {
    #[cfg(windows)]
    { native::elevate(change) }
    #[cfg(not(windows))]
    { let _ = change.words(); Err(DECLINED.into()) }
}

/// `--companion-firewall …`, started elevated by Aster itself: one change, then the end.
pub(super) fn from_command_line() {
    #[cfg(windows)]
    {
        let arguments: Vec<String> = std::env::args().skip(2).collect();
        let done = Change::parse(&arguments).is_some_and(native::apply);
        std::process::exit(if done { 0 } else { 1 });
    }
}

/// While Aster is uninstalled. Without administrator rights the rule stays, for a program that is gone.
pub(super) fn leave() {
    #[cfg(windows)]
    if present() { native::apply(Change::Close); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_elevated_process_takes_only_its_own_words() {
        for change in [Change::Open(Reach::Home), Change::Open(Reach::Vpn), Change::Close] {
            assert_eq!(Change::parse(&change.words().map(str::to_owned)), Some(change));
        }
        for wrong in [&["open"][..], &["open", "any"], &["open", "home", "80"], &["close"], &[]] {
            assert_eq!(Change::parse(&wrong.iter().map(|word| word.to_string()).collect::<Vec<_>>()), None);
        }
    }

    #[test]
    fn a_rule_open_to_everyone_is_not_the_one_aster_wrote() {
        assert!(Reach::Home.matches("LocalSubnet") && Reach::Vpn.matches("100.64.0.0/255.192.0.0"));
        for remote in ["*", "", "LocalSubnet,8.8.8.8/255.255.255.255", "100.64.0.0/255.0.0.0"] {
            assert!(!Reach::Home.matches(remote) && !Reach::Vpn.matches(remote), "{remote}");
        }
        assert_eq!(Reach::of("100.100.1.2".parse().unwrap()), Reach::Vpn);
        assert_eq!(Reach::of("192.168.1.2".parse().unwrap()), Reach::Home);
    }
}
