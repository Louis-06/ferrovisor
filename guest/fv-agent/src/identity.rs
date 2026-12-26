//! Nom d'ordinateur d'une VM clonée : l'hôte envoie `SetIdentity` au premier démarrage du clone. Traité par le
//! service ; Windows prend le nouveau nom au redémarrage suivant.

use std::ptr::null_mut;

use fv_agent_proto::{GuestMessage, HostMessage};
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::NetworkManagement::NetManagement::{
    NetApiBufferFree, NetGetJoinInformation, NetSetupDomainName,
};
use windows_sys::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW, SetComputerNameExW,
};

use crate::win::{log, wide};

pub fn handle(msg: &HostMessage, send: fn(GuestMessage)) {
    let HostMessage::SetIdentity { hostname, .. } = msg else {
        return;
    };
    let (ok, message) = match rename(hostname) {
        Ok(m) => (true, m),
        Err(e) => (false, e),
    };
    log(
        if ok { "INFO" } else { "WARN" },
        &format!("nom d'ordinateur : {message}"),
    );
    send(GuestMessage::IdentityResult {
        ok,
        hostname: hostname.clone(),
        machine_id_changed: false,
        ssh_keys_changed: false,
        message,
    });
}

fn rename(name: &str) -> Result<String, String> {
    if !crate::logic::valid_computer_name(name) {
        return Err("nom refusé".into());
    }
    if in_domain() {
        // Renommer ici romprait le lien avec le domaine : à faire par son administrateur.
        return Ok("ordinateur membre d'un domaine, nom gardé".into());
    }
    if current().is_some_and(|c| c.eq_ignore_ascii_case(name)) {
        return Ok("déjà en place".into());
    }
    let w = wide(name);
    // SAFETY: chaîne UTF-16 terminée par zéro, valide pendant l'appel.
    if unsafe { SetComputerNameExW(ComputerNamePhysicalDnsHostname, w.as_ptr()) } == 0 {
        // SAFETY: sans condition.
        return Err(format!("refusé par Windows (erreur {})", unsafe {
            GetLastError()
        }));
    }
    Ok("changé, au prochain redémarrage de Windows".into())
}

fn current() -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: tampon de `len` caractères ; `len` reçoit la longueur sans le zéro final.
    let ok =
        unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut len) };
    (ok != 0).then(|| String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]))
}

fn in_domain() -> bool {
    let (mut name, mut status) = (null_mut(), 0);
    // SAFETY: pointeurs de sortie valides ; le tampon est rendu par `NetApiBufferFree`.
    unsafe {
        let rc = NetGetJoinInformation(std::ptr::null(), &mut name, &mut status);
        if !name.is_null() {
            NetApiBufferFree(name.cast());
        }
        rc == 0 && status == NetSetupDomainName
    }
}
