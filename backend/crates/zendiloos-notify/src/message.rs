//! Notifications in words, for channels that leave the interface (email,
//! webhooks). The interface words them itself; these texts follow it.

use crate::Notification;

/// The language a channel's messages are written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    English,
    German,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "en" => Some(Self::English),
            "de" => Some(Self::German),
            _ => None,
        }
    }
}

/// A notification as a subject line and a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub title: String,
    pub body: String,
}

/// Words `notification` from the NAS `host` in `language`.
pub fn message(notification: &Notification, host: &str, language: Language) -> Message {
    let param = |key: &str| notification.params.get(key).map_or("", String::as_str);
    let errors: u64 = param("errors").parse().unwrap_or(0);
    let german = language == Language::German;
    let (title, body) = match notification.code.as_str() {
        "pool_trouble" => {
            let state = pool_state(param("state"), german);
            if german {
                (
                    format!("Pool {} ist {state}", param("pool")),
                    "Unter Speicher sehen Sie, welche Platte betroffen ist.".to_owned(),
                )
            } else {
                (
                    format!("Pool {} is {state}", param("pool")),
                    "Open Storage to see which disk is affected.".to_owned(),
                )
            }
        }
        "pool_recovered" if german => (format!("Pool {} ist wieder intakt", param("pool")), String::new()),
        "pool_recovered" => (format!("Pool {} is healthy again", param("pool")), String::new()),
        "resilver_finished" if german => (
            format!("Pool {} ist wiederhergestellt", param("pool")),
            count(errors, "Keine Fehler.", "Ein Fehler wurde gefunden.", "Fehler wurden gefunden."),
        ),
        "resilver_finished" => (
            format!("Pool {} is rebuilt", param("pool")),
            count(errors, "No errors.", "One error was found.", "errors were found."),
        ),
        "scrub_finished" if german => (
            format!("Datenprüfung von {} abgeschlossen", param("pool")),
            count(
                errors,
                "Keine Fehler.",
                "Ein Fehler wurde gefunden und behoben.",
                "Fehler wurden gefunden und behoben.",
            ),
        ),
        "scrub_finished" => (
            format!("Data check of {} finished", param("pool")),
            count(
                errors,
                "No errors.",
                "One error was found and repaired.",
                "errors were found and repaired.",
            ),
        ),
        "pool_data_errors" if german => (
            format!("Pool {} hat beschädigte Dateien", param("pool")),
            format!(
                "{} ZFS kann sie nicht reparieren. Spielen Sie sie aus einer Sicherung zurück, bevor die nächsten \
                 Sicherungen die guten Kopien verdrängen.",
                match param("files") {
                    "1" => "Eine Datei hat Fehler.".to_owned(),
                    files => format!("{files} Dateien haben Fehler."),
                }
            ),
        ),
        "pool_data_errors" => (
            format!("Pool {} has damaged files", param("pool")),
            format!(
                "{} ZFS cannot repair them. Restore them from a backup before the next backups replace the good \
                 copies.",
                match param("files") {
                    "1" => "One file has errors.".to_owned(),
                    files => format!("{files} files have errors."),
                }
            ),
        ),
        "vms_not_started" if german => (
            "Virtuelle Maschinen nicht gestartet".to_owned(),
            format!(
                "Sie starten mit dem NAS, blieben aber aus: {}. Starten Sie sie von Hand; schlägt das fehl, steht \
                 dort, woran es liegt.",
                param("names")
            ),
        ),
        "vms_not_started" => (
            "Virtual machines did not start".to_owned(),
            format!(
                "They start with the NAS but stayed off: {}. Start them by hand; should that fail, it says why.",
                param("names")
            ),
        ),
        "volume_filling" if german => (
            format!("Pool {} ist zu {} % voll", param("pool"), param("percent")),
            "Geben Sie Platz frei oder erweitern Sie, bevor er voll ist.".to_owned(),
        ),
        "volume_filling" => (
            format!("Pool {} is {} % full", param("pool"), param("percent")),
            "Free up space or add disks before it is full.".to_owned(),
        ),
        "disk_health" => {
            let failing = param("health") == "failing";
            let model = match param("model") {
                "" => param("disk"),
                model => model,
            };
            // As the interface names it: with its slot where the enclosure places it.
            let disk = match (param("slot"), param("group")) {
                ("", _) => param("disk").to_owned(),
                (slot, "") => format!("{} ({slot})", param("disk")),
                (slot, group) => format!("{} ({slot}, {group})", param("disk")),
            };
            // An eMMC is soldered to the board: the system moves instead.
            let emmc = param("source") == "emmc";
            if german {
                let health = if failing { "kritisch" } else { "auffällig" };
                let body = if emmc {
                    format!(
                        "{model}: Der Verschleiß des eMMC ist {health}. Ziehen Sie das System rechtzeitig auf eine andere Platte um."
                    )
                } else {
                    format!("{model}: SMART-Zustand ist {health}. Planen Sie den Austausch.")
                };
                (format!("Platte {disk} meldet Probleme"), body)
            } else {
                let health = if failing { "failing" } else { "worrying" };
                let body = if emmc {
                    format!("{model}: the eMMC's wear is {health}. Move the system to another disk in time.")
                } else {
                    format!("{model}: SMART health is {health}. Plan to replace it.")
                };
                (format!("Disk {disk} reports problems"), body)
            }
        }
        "snapshot_failed" if german => (
            format!("Kein Snapshot von {}", param("share")),
            "Ein geplanter Snapshot konnte nicht aufgenommen werden. Ist das Volume der Freigabe da?"
                .to_owned(),
        ),
        "snapshot_failed" => (
            format!("No snapshot of {}", param("share")),
            "A scheduled snapshot could not be taken. Is the share's volume there?".to_owned(),
        ),
        "vm_snapshot_failed" if german => (
            format!("Kein Snapshot von {}", param("vm")),
            format!(
                "Geplante Snapshots virtueller Maschinen schlagen fehl: {}\nDie App „Virtuelle Maschinen“ zeigt die Snapshots.",
                param("reason")
            ),
        ),
        "vm_snapshot_failed" => (
            format!("No snapshot of {}", param("vm")),
            format!(
                "Scheduled snapshots of virtual machines fail: {}\nThe Virtual machines app shows the snapshots.",
                param("reason")
            ),
        ),
        "image_updates_failed" if german => (
            "Docker-Images nicht aktualisiert".to_owned(),
            match param("names") {
                "" => format!("Die geplante Aktualisierung kam nicht zustande: {}", param("reason")),
                names => format!(
                    "Die geplante Aktualisierung schlug fehl für {names}: {}\nPrüfen Sie unter Docker, ob alles läuft.",
                    param("reason")
                ),
            },
        ),
        "image_updates_failed" => (
            "Docker images not updated".to_owned(),
            match param("names") {
                "" => format!("The scheduled update did not come about: {}", param("reason")),
                names => format!(
                    "The scheduled update failed for {names}: {}\nCheck under Docker that everything runs.",
                    param("reason")
                ),
            },
        ),
        "docker_backup_failed" if german => (
            format!("Keine Sicherung des Volumes {}", param("volume")),
            format!(
                "{}\nDie Container, die es nutzen, laufen wieder. Unter Docker → Volumes sehen Sie die Sicherungen.",
                param("reason")
            ),
        ),
        "docker_backup_failed" => (
            format!("No backup of the volume {}", param("volume")),
            format!(
                "{}\nThe containers that use it run again. Docker → Volumes shows its backups.",
                param("reason")
            ),
        ),
        "configuration_backup_failed" if german => (
            "Keine Sicherung der Konfiguration".to_owned(),
            format!(
                "{}\nSystemsteuerung → Konfigurationssicherung zeigt den Plan und den letzten Lauf.",
                param("reason")
            ),
        ),
        "configuration_backup_failed" => (
            "No backup of the configuration".to_owned(),
            format!(
                "{}\nControl panel → Configuration backup shows the plan and the last run.",
                param("reason")
            ),
        ),
        "backup_failed" if german => (
            format!("Sicherung „{}“ fehlgeschlagen", param("task")),
            format!("{}\nIm Protokoll der App „Sicherung“ steht, was geschah.", param("reason")),
        ),
        "backup_failed" => (
            format!("Backup \"{}\" failed", param("task")),
            format!("{}\nThe Backup app's log says what happened.", param("reason")),
        ),
        "backup_partial" if german => (
            format!("Sicherung „{}“ unvollständig", param("task")),
            format!(
                "Einige Dateien konnten nicht gelesen werden oder verschwanden währenddessen:\n{}",
                param("reason")
            ),
        ),
        "backup_partial" => (
            format!("Backup \"{}\" is incomplete", param("task")),
            format!("Some files could not be read, or vanished meanwhile:\n{}", param("reason")),
        ),
        "backup_succeeded" if german => (
            format!("Sicherung „{}“ abgeschlossen", param("task")),
            format!("{} Dateien übertragen.", param("files")),
        ),
        "backup_succeeded" => {
            (format!("Backup \"{}\" done", param("task")), format!("{} files transferred.", param("files")))
        }
        "removable_pulled" if german => (
            format!("{} wurde abgezogen, ohne ausgeworfen zu werden", param("drive")),
            "Werfen Sie Laufwerke aus, bevor Sie sie abziehen; was gerade geschrieben wurde, kann fehlen."
                .to_owned(),
        ),
        "removable_pulled" => (
            format!("{} was pulled out without being ejected", param("drive")),
            "Eject drives before pulling them out; what was being written may be missing.".to_owned(),
        ),
        "updates_available" => {
            let (packages, security, version) = (param("packages"), param("security"), param("version"));
            let body = match (german, version) {
                (true, "") => format!("{packages} Debian-Pakete, davon {security} Sicherheitsupdates."),
                (true, version) => {
                    format!(
                        "zendiloOS {version} und {packages} Debian-Pakete, davon {security} Sicherheitsupdates."
                    )
                }
                (false, "") => format!("{packages} Debian packages, {security} of them security updates."),
                (false, version) => {
                    format!(
                        "zendiloOS {version} and {packages} Debian packages, {security} of them security updates."
                    )
                }
            };
            let title = if german { "Updates verfügbar" } else { "Updates available" };
            (title.to_owned(), body)
        }
        "updates_installed" => {
            let body = match (german, param("zfs_ready") == "false", param("restart") == "true") {
                (true, true, _) => {
                    "Das ZFS-Modul fehlt für den neuen Kernel. Starten Sie das NAS nicht neu, bevor es gebaut ist."
                }
                (false, true, _) => {
                    "The ZFS module is missing for the new kernel. Do not restart the NAS before it is built."
                }
                (true, false, true) => "Ein neuer Kernel wartet auf einen Neustart des NAS.",
                (false, false, true) => "A new kernel waits for the NAS to restart.",
                (true, false, false) => "zendiloOS und die Debian-Pakete sind aktuell.",
                (false, false, false) => "zendiloOS and the Debian packages are current.",
            };
            let title = if german { "Updates installiert" } else { "Updates installed" };
            (title.to_owned(), body.to_owned())
        }
        "updates_failed" if german => (
            "Update fehlgeschlagen".to_owned(),
            "Unter Systemsteuerung → Updates steht, woran es lag.".to_owned(),
        ),
        "updates_failed" => ("Update failed".to_owned(), "Control panel → Updates says why.".to_owned()),
        "pools_not_imported" if german => (
            "Pools nicht importiert".to_owned(),
            format!(
                "Die Konfiguration nennt Pools, die nicht importiert sind ({}). Unter Speicher → Pools lassen sie \
                 sich importieren.",
                param("names")
            ),
        ),
        "pools_not_imported" => (
            "Pools not imported".to_owned(),
            format!(
                "The configuration names pools that are not imported ({}). Storage → Pools imports them.",
                param("names")
            ),
        ),
        "pools_not_the_configurations" if german => (
            "Pools sind nicht die der Konfiguration".to_owned(),
            format!(
                "Importiert sind Pools unter dem Namen, den die Konfiguration einem anderen Pool gibt ({}); \
                 ihre Volumes werden nicht eingehängt. Unter Speicher → Pools lassen sie sich als die der \
                 Konfiguration übernehmen.",
                param("names")
            ),
        ),
        "pools_not_the_configurations" => (
            "Pools are not the configuration's".to_owned(),
            format!(
                "Pools are imported under the names the configuration gives other pools ({}); their volumes are \
                 not mounted. Storage → Pools takes them as the configuration's.",
                param("names")
            ),
        ),
        "network_drift" if german => (
            "Netzwerkdateien geändert".to_owned(),
            format!(
                "Die Netzwerkdateien von zendiloOS weichen von seinen Einstellungen ab ({}). Unter Systemsteuerung \
                 → Netzwerk lassen sie sich wiederherstellen oder übernehmen.",
                param("names")
            ),
        ),
        "network_drift" => (
            "Network files changed".to_owned(),
            format!(
                "zendiloOS's network files differ from its settings ({}). Control panel → Network restores the \
                 settings or keeps the files.",
                param("names")
            ),
        ),
        "ups_on_battery" => {
            // What happens next, by the rule set, and what the battery holds.
            let rule = match (param("when"), german) {
                ("charge_below", true) => format!(
                    "Kommt der Strom nicht rechtzeitig zurück, fährt zendiloOS herunter, sobald der Ladestand unter \
                     {} % fällt.",
                    param("percent")
                ),
                ("charge_below", false) => format!(
                    "Unless the power returns in time, zendiloOS shuts down when the charge falls below {} %.",
                    param("percent")
                ),
                ("after_minutes", true) => format!(
                    "Kommt der Strom nicht rechtzeitig zurück, fährt zendiloOS nach {} min auf Akku herunter.",
                    param("minutes")
                ),
                ("after_minutes", false) => format!(
                    "Unless the power returns in time, zendiloOS shuts down after {} min on battery.",
                    param("minutes")
                ),
                (_, true) => "Kommt der Strom nicht rechtzeitig zurück, fährt zendiloOS herunter, sobald die USV \
                              ihren Akku als fast leer meldet."
                    .to_owned(),
                (_, false) => "Unless the power returns in time, zendiloOS shuts down when the UPS reports its \
                               battery as low."
                    .to_owned(),
            };
            let battery = match (param("charge"), param("runtime"), german) {
                ("", _, _) => String::new(),
                (charge, "", true) => format!(" Der Akku ist zu {charge} % geladen."),
                (charge, "", false) => format!(" The battery is at {charge} %."),
                (charge, runtime, true) => {
                    format!(" Der Akku ist zu {charge} % geladen und reicht für etwa {runtime} min.")
                }
                (charge, runtime, false) => {
                    format!(" The battery is at {charge} % and lasts about {runtime} min.")
                }
            };
            let title =
                if german { "Stromausfall: die USV läuft auf Akku" } else { "Power cut: the UPS runs on battery" };
            (title.to_owned(), format!("{rule}{battery}"))
        }
        "ups_shutdown" => {
            let body = match (param("why") == "time", german) {
                (true, true) => {
                    "Das NAS lief so lange auf Akku, wie es unter Systemsteuerung → USV eingestellt ist."
                }
                (true, false) => "The NAS has run on battery for as long as Control panel → UPS allows.",
                (false, true) => "Der Akku der USV ist fast leer.",
                (false, false) => "The UPS's battery is almost empty.",
            };
            let title =
                if german { "Stromausfall: das NAS fährt herunter" } else { "Power cut: the NAS shuts down" };
            (title.to_owned(), body.to_owned())
        }
        "ups_on_mains" if german => (
            "Strom ist zurück".to_owned(),
            "Die USV läuft wieder am Netz und lädt ihren Akku.".to_owned(),
        ),
        "ups_on_mains" => (
            "The power is back".to_owned(),
            "The UPS runs on mains again and charges its battery.".to_owned(),
        ),
        "ups_unreachable" if german => (
            "Die USV antwortet nicht".to_owned(),
            "zendiloOS bekommt den Zustand der USV nicht mehr: Ein Stromausfall bliebe unbemerkt. Unter \
             Systemsteuerung → USV steht, wo sie angeschlossen ist; prüfen Sie Kabel oder Netzwerk."
                .to_owned(),
        ),
        "ups_unreachable" => (
            "The UPS does not answer".to_owned(),
            "zendiloOS no longer gets the UPS's state: a power cut would go unnoticed. Control panel → UPS says \
             where it is connected; check the cable or the network."
                .to_owned(),
        ),
        "ups_replace_battery" if german => (
            "Die USV verlangt einen neuen Akku".to_owned(),
            "Die USV meldet, dass ihr Akku ersetzt werden muss. Bis dahin hält sie einen Stromausfall womöglich \
             nicht mehr durch."
                .to_owned(),
        ),
        "ups_replace_battery" => (
            "The UPS asks for a new battery".to_owned(),
            "The UPS reports that its battery needs replacing. Until then it may not carry the NAS through a \
             power cut."
                .to_owned(),
        ),
        "tailscale_key_expires" if german => (
            match param("days") {
                "1" => "Der Tailscale-Schlüssel des NAS läuft bis morgen ab".to_owned(),
                days => format!("Der Tailscale-Schlüssel des NAS läuft in {days} Tagen ab"),
            },
            "Danach ist das NAS über Tailscale nicht mehr erreichbar, bis es neu angemeldet wird. In der \
             Tailscale-Verwaltung lässt sich der Schlüssel verlängern oder sein Ablauf für das NAS abschalten."
                .to_owned(),
        ),
        "tailscale_key_expires" => (
            match param("days") {
                "1" => "The NAS's Tailscale key expires within a day".to_owned(),
                days => format!("The NAS's Tailscale key expires in {days} days"),
            },
            "The NAS can then no longer be reached through Tailscale until it is signed in anew. Tailscale's \
             admin console can extend the key, or switch its expiry off for the NAS."
                .to_owned(),
        ),
        "tailscale_key_expired" if german => (
            "Der Tailscale-Schlüssel des NAS ist abgelaufen".to_owned(),
            "Das NAS ist über Tailscale nicht mehr erreichbar. Unter Systemsteuerung → Dienste → Tailscale \
             lässt es sich aus dem eigenen Netz neu anmelden."
                .to_owned(),
        ),
        "tailscale_key_expired" => (
            "The NAS's Tailscale key has expired".to_owned(),
            "The NAS can no longer be reached through Tailscale. Control panel → Services → Tailscale signs it \
             in anew, from your own network."
                .to_owned(),
        ),
        "certificate_renewed" if german => (
            format!("Zertifikat für {} erneuert", param("name")),
            "Let's Encrypt hat das Zertifikat erneuert; zeigt die Weboberfläche es, nutzt sie es schon."
                .to_owned(),
        ),
        "certificate_renewed" => (
            format!("Certificate for {} renewed", param("name")),
            "Let's Encrypt renewed the certificate; if the web interface shows it, it uses it already."
                .to_owned(),
        ),
        "certificate_renewal_failed" if german => (
            format!("Zertifikat für {} nicht erneuert", param("name")),
            format!(
                "{}\nDas bisherige gilt weiter, bis es abläuft; morgen wird es erneut versucht.",
                param("reason")
            ),
        ),
        "certificate_renewal_failed" => (
            format!("Certificate for {} not renewed", param("name")),
            format!("{}\nThe current one holds until it ends; it is tried again tomorrow.", param("reason")),
        ),
        "certificate_not_taken" if german => (
            format!("Neues Zertifikat für {} nicht übernommen", param("name")),
            format!(
                "{}\nDie Weboberfläche zeigt weiter das bisherige. In der Systemsteuerung unter Dienste, \
                 Let’s Encrypt, lässt es sich erneut ausstellen.",
                param("reason")
            ),
        ),
        "certificate_not_taken" => (
            format!("New certificate for {} not taken", param("name")),
            format!(
                "{}\nThe web interface still shows the one before. Issue it again in the control panel under \
                 Services, Let’s Encrypt.",
                param("reason")
            ),
        ),
        "address_blocked" => {
            let smb = param("service") == "smb";
            if german {
                let cause = if smb {
                    "Von dort kamen zu viele falsche Passwörter über SMB (Windows-Freigaben)."
                } else {
                    "Von dort kamen zu viele fehlgeschlagene Anmeldungen an der Weboberfläche."
                };
                (
                    format!("Adresse {} gesperrt", param("address")),
                    format!(
                        "{cause} Anmeldungen von dort sind an der Weboberfläche und über SMB gesperrt. Unter \
                         Systemsteuerung → Sicherheit lässt sich die Sperre aufheben."
                    ),
                )
            } else {
                let cause = if smb {
                    "Too many wrong passwords came from there over SMB (Windows shares)."
                } else {
                    "Too many failed sign-ins to the web interface came from there."
                };
                (
                    format!("Address {} blocked", param("address")),
                    format!(
                        "{cause} Sign-ins from there are refused by the web interface and over SMB. Control \
                         panel → Security lifts the block."
                    ),
                )
            }
        }
        "firewall_blocked" => {
            let service = blocked_service(param("service"), param("project"), german);
            if german {
                (
                    format!("Die Firewall sperrt {service}"),
                    "Keine Regel lässt eine Adresse durch. Unter Systemsteuerung → Sicherheit → Firewall lässt \
                     es sich freigeben."
                        .to_owned(),
                )
            } else {
                (
                    format!("The firewall blocks {service}"),
                    "No rule lets any address in. Allow it under Control panel → Security → Firewall."
                        .to_owned(),
                )
            }
        }
        "channel_test" if german => (
            "Testnachricht".to_owned(),
            "Dieser Kanal erreicht Sie. So kommen Meldungen des NAS an.".to_owned(),
        ),
        "channel_test" => (
            "Test message".to_owned(),
            "This channel reaches you. This is how the NAS will tell you.".to_owned(),
        ),
        // A code this version does not word yet: its parameters.
        code => {
            let params: Vec<String> = notification.params.iter().map(|(k, v)| format!("{k}: {v}")).collect();
            (code.replace('_', " "), params.join("\n"))
        }
    };
    Message { title: format!("[{host}] {title}"), body }
}

/// A service the firewall blocks, by its key (`smb`, `project:<name>`).
fn blocked_service(key: &str, project: &str, german: bool) -> String {
    match (key, german) {
        ("web_interface", false) => "the web interface".to_owned(),
        ("web_interface", true) => "die Weboberfläche".to_owned(),
        ("smb", _) => "SMB".to_owned(),
        ("nfs", _) => "NFS".to_owned(),
        ("ssh", _) => "SSH".to_owned(),
        ("discovery", false) => "network discovery".to_owned(),
        ("discovery", true) => "die Netzwerkerkennung".to_owned(),
        ("ups", false) => "the UPS server (NUT)".to_owned(),
        ("ups", true) => "den USV-Server (NUT)".to_owned(),
        (_, false) if !project.is_empty() => format!("the Docker project {project}"),
        (_, true) if !project.is_empty() => format!("das Docker-Projekt {project}"),
        (key, _) => key.to_owned(),
    }
}

fn count(errors: u64, none: &str, one: &str, many: &str) -> String {
    match errors {
        0 => none.to_owned(),
        1 => one.to_owned(),
        n => format!("{n} {many}"),
    }
}

fn pool_state(state: &str, german: bool) -> &str {
    match (state, german) {
        ("degraded", false) => "degraded",
        ("degraded", true) => "beeinträchtigt",
        ("faulted", false) => "failed",
        ("faulted", true) => "ausgefallen",
        ("unavailable", false) => "unavailable",
        ("unavailable", true) => "nicht verfügbar",
        ("suspended", false) => "suspended",
        ("suspended", true) => "angehalten",
        ("offline", _) => "offline",
        ("removed", false) => "removed",
        ("removed", true) => "entfernt",
        (_, false) => "in an unknown state",
        (_, true) => "in einem unbekannten Zustand",
    }
}

#[cfg(test)]
mod tests {
    use zendiloos_kernel::Timestamp;

    use super::*;
    use crate::Level;

    fn notification(code: &str, params: &[(&str, &str)]) -> Notification {
        Notification {
            id: 1,
            at: Timestamp::from_unix_seconds(0),
            level: Level::Warning,
            code: code.to_owned(),
            params: params.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        }
    }

    #[test]
    fn notifications_are_worded_as_in_the_interface() {
        let degraded = notification("pool_trouble", &[("pool", "tank"), ("state", "degraded")]);
        assert_eq!(
            message(&degraded, "nas", Language::English),
            Message {
                title: "[nas] Pool tank is degraded".into(),
                body: "Open Storage to see which disk is affected.".into()
            }
        );
        assert_eq!(message(&degraded, "nas", Language::German).title, "[nas] Pool tank ist beeinträchtigt");
        let scrub = notification("scrub_finished", &[("pool", "tank"), ("errors", "3")]);
        assert_eq!(message(&scrub, "nas", Language::English).body, "3 errors were found and repaired.");
        let disk =
            notification("disk_health", &[("disk", "sda"), ("model", "WD RED"), ("health", "failing")]);
        assert_eq!(
            message(&disk, "nas", Language::German).body,
            "WD RED: SMART-Zustand ist kritisch. Planen Sie den Austausch."
        );
        let emmc =
            notification("disk_health", &[("disk", "mmcblk0"), ("health", "warning"), ("source", "emmc")]);
        assert_eq!(
            message(&emmc, "nas", Language::English).body,
            "mmcblk0: the eMMC's wear is worrying. Move the system to another disk in time."
        );
        assert!(message(&emmc, "nas", Language::German).body.contains("Verschleiß des eMMC ist auffällig"));
    }

    #[test]
    fn every_known_code_is_worded_in_both_languages() {
        let cases = [
            (
                "pool_recovered",
                vec![("pool", "tank")],
                "Pool tank is healthy again",
                "Pool tank ist wieder intakt",
            ),
            (
                "resilver_finished",
                vec![("pool", "tank")],
                "Pool tank is rebuilt",
                "Pool tank ist wiederhergestellt",
            ),
            (
                "scrub_finished",
                vec![("pool", "tank")],
                "Data check of tank finished",
                "Datenprüfung von tank abgeschlossen",
            ),
            (
                "pool_data_errors",
                vec![("pool", "tank"), ("files", "3")],
                "Pool tank has damaged files",
                "Pool tank hat beschädigte Dateien",
            ),
            (
                "vms_not_started",
                vec![("names", "web")],
                "Virtual machines did not start",
                "Virtuelle Maschinen nicht gestartet",
            ),
            (
                "volume_filling",
                vec![("pool", "tank"), ("percent", "91")],
                "Pool tank is 91 % full",
                "Pool tank ist zu 91 % voll",
            ),
            (
                "disk_health",
                vec![("disk", "sda"), ("health", "warning")],
                "Disk sda reports problems",
                "Platte sda meldet Probleme",
            ),
            (
                "disk_health",
                vec![("disk", "sda"), ("health", "warning"), ("slot", "Bay 1"), ("group", "Front bays")],
                "Disk sda (Bay 1, Front bays) reports problems",
                "Platte sda (Bay 1, Front bays) meldet Probleme",
            ),
            (
                "snapshot_failed",
                vec![("share", "photos")],
                "No snapshot of photos",
                "Kein Snapshot von photos",
            ),
            ("channel_test", vec![], "Test message", "Testnachricht"),
            (
                "vm_snapshot_failed",
                vec![("vm", "office"), ("reason", "no such domain")],
                "No snapshot of office",
                "Kein Snapshot von office",
            ),
            (
                "image_updates_failed",
                vec![("names", "stack"), ("reason", "port is already allocated")],
                "Docker images not updated",
                "Docker-Images nicht aktualisiert",
            ),
            (
                "docker_backup_failed",
                vec![("volume", "tesla_db"), ("reason", "No space left on device")],
                "No backup of the volume tesla_db",
                "Keine Sicherung des Volumes tesla_db",
            ),
            (
                "configuration_backup_failed",
                vec![("reason", "No space left on device")],
                "No backup of the configuration",
                "Keine Sicherung der Konfiguration",
            ),
            (
                "backup_failed",
                vec![("task", "Photos"), ("reason", "Connection refused")],
                "Backup \"Photos\" failed",
                "Sicherung „Photos“ fehlgeschlagen",
            ),
            (
                "backup_partial",
                vec![("task", "Photos"), ("reason", "file has vanished")],
                "Backup \"Photos\" is incomplete",
                "Sicherung „Photos“ unvollständig",
            ),
            (
                "backup_succeeded",
                vec![("task", "Photos"), ("files", "12")],
                "Backup \"Photos\" done",
                "Sicherung „Photos“ abgeschlossen",
            ),
            (
                "firewall_blocked",
                vec![("service", "smb")],
                "The firewall blocks SMB",
                "Die Firewall sperrt SMB",
            ),
            (
                "firewall_blocked",
                vec![("service", "web_interface")],
                "The firewall blocks the web interface",
                "Die Firewall sperrt die Weboberfläche",
            ),
            (
                "firewall_blocked",
                vec![("service", "discovery")],
                "The firewall blocks network discovery",
                "Die Firewall sperrt die Netzwerkerkennung",
            ),
            (
                "firewall_blocked",
                vec![("service", "nfs")],
                "The firewall blocks NFS",
                "Die Firewall sperrt NFS",
            ),
            (
                "firewall_blocked",
                vec![("service", "ssh")],
                "The firewall blocks SSH",
                "Die Firewall sperrt SSH",
            ),
            (
                "firewall_blocked",
                vec![("service", "ups")],
                "The firewall blocks the UPS server (NUT)",
                "Die Firewall sperrt den USV-Server (NUT)",
            ),
            (
                "firewall_blocked",
                vec![("service", "project:media"), ("project", "media")],
                "The firewall blocks the Docker project media",
                "Die Firewall sperrt das Docker-Projekt media",
            ),
            (
                "firewall_blocked",
                vec![("service", "odd")],
                "The firewall blocks odd",
                "Die Firewall sperrt odd",
            ),
            (
                "certificate_renewed",
                vec![("name", "nas.example.org")],
                "Certificate for nas.example.org renewed",
                "Zertifikat für nas.example.org erneuert",
            ),
            (
                "certificate_renewal_failed",
                vec![("name", "nas.example.org"), ("reason", "acme.sh: Verify error")],
                "Certificate for nas.example.org not renewed",
                "Zertifikat für nas.example.org nicht erneuert",
            ),
            (
                "certificate_not_taken",
                vec![("name", "nas.example.org"), ("reason", "nginx: emerg")],
                "New certificate for nas.example.org not taken",
                "Neues Zertifikat für nas.example.org nicht übernommen",
            ),
            (
                "removable_pulled",
                vec![("drive", "STICK")],
                "STICK was pulled out without being ejected",
                "STICK wurde abgezogen, ohne ausgeworfen zu werden",
            ),
            (
                "network_drift",
                vec![("names", "enp1s0, br0"), ("count", "2")],
                "Network files changed",
                "Netzwerkdateien geändert",
            ),
            (
                "ups_on_battery",
                vec![("when", "low_battery")],
                "Power cut: the UPS runs on battery",
                "Stromausfall: die USV läuft auf Akku",
            ),
            (
                "ups_shutdown",
                vec![("why", "battery")],
                "Power cut: the NAS shuts down",
                "Stromausfall: das NAS fährt herunter",
            ),
            ("ups_on_mains", vec![], "The power is back", "Strom ist zurück"),
            ("ups_unreachable", vec![], "The UPS does not answer", "Die USV antwortet nicht"),
            (
                "ups_replace_battery",
                vec![],
                "The UPS asks for a new battery",
                "Die USV verlangt einen neuen Akku",
            ),
            (
                "tailscale_key_expires",
                vec![("days", "14")],
                "The NAS's Tailscale key expires in 14 days",
                "Der Tailscale-Schlüssel des NAS läuft in 14 Tagen ab",
            ),
            (
                "tailscale_key_expired",
                vec![],
                "The NAS's Tailscale key has expired",
                "Der Tailscale-Schlüssel des NAS ist abgelaufen",
            ),
            (
                "pools_not_imported",
                vec![("names", "tank"), ("count", "1")],
                "Pools not imported",
                "Pools nicht importiert",
            ),
            (
                "pools_not_the_configurations",
                vec![("names", "tank"), ("count", "1")],
                "Pools are not the configuration's",
                "Pools sind nicht die der Konfiguration",
            ),
        ];
        for (code, params, english, german) in cases {
            let notification = notification(code, &params);
            let (en, de) = (
                message(&notification, "nas", Language::English),
                message(&notification, "nas", Language::German),
            );
            assert_eq!(en.title, format!("[nas] {english}"));
            assert_eq!(de.title, format!("[nas] {german}"));
        }
        let worrying = notification("disk_health", &[("disk", "sda"), ("health", "warning")]);
        assert_eq!(
            message(&worrying, "nas", Language::English).body,
            "sda: SMART health is worrying. Plan to replace it."
        );
        assert!(message(&worrying, "nas", Language::German).body.contains("auffällig"));
    }

    #[test]
    fn updates_are_worded_with_what_they_bring() {
        let body = |code, params: &[(&str, &str)], language| {
            message(&notification(code, params), "nas", language).body
        };
        let debian = [("packages", "12"), ("security", "3")];
        assert_eq!(
            body("updates_available", &debian, Language::English),
            "12 Debian packages, 3 of them security updates."
        );
        let both = [("packages", "12"), ("security", "3"), ("version", "0.2.0")];
        assert_eq!(
            body("updates_available", &both, Language::German),
            "zendiloOS 0.2.0 und 12 Debian-Pakete, davon 3 Sicherheitsupdates."
        );
        assert!(body("updates_available", &both, Language::English).starts_with("zendiloOS 0.2.0 and"));
        assert!(body("updates_available", &debian, Language::German).starts_with("12 Debian-Pakete"));
        let current = [("restart", "false"), ("zfs_ready", "true")];
        assert_eq!(
            body("updates_installed", &current, Language::English),
            "zendiloOS and the Debian packages are current."
        );
        assert!(body("updates_installed", &current, Language::German).contains("aktuell"));
        let kernel = [("restart", "true"), ("zfs_ready", "true")];
        assert!(body("updates_installed", &kernel, Language::English).contains("restart"));
        assert!(body("updates_installed", &kernel, Language::German).contains("Neustart"));
        let no_zfs = [("restart", "true"), ("zfs_ready", "false")];
        assert!(body("updates_installed", &no_zfs, Language::English).contains("ZFS module is missing"));
        assert!(body("updates_installed", &no_zfs, Language::German).contains("ZFS-Modul fehlt"));
        let failed = notification("updates_failed", &[("error", "apt")]);
        assert_eq!(message(&failed, "nas", Language::English).title, "[nas] Update failed");
        assert_eq!(message(&failed, "nas", Language::German).title, "[nas] Update fehlgeschlagen");
        assert_eq!(body("updates_failed", &[], Language::English), "Control panel → Updates says why.");
        assert!(body("updates_failed", &[], Language::German).contains("Systemsteuerung → Updates"));
        assert_eq!(
            message(&notification("updates_installed", &current), "nas", Language::German).title,
            "[nas] Updates installiert"
        );
        assert_eq!(
            message(&notification("updates_available", &debian), "nas", Language::English).title,
            "[nas] Updates available"
        );
    }

    #[test]
    fn a_power_cut_says_what_happens_next_and_a_shutdown_why() {
        let body = |code, params: &[(&str, &str)], language| {
            message(&notification(code, params), "nas", language).body
        };
        let cut = |params: &[(&str, &str)], language| body("ups_on_battery", params, language);
        assert_eq!(
            cut(&[("when", "low_battery")], Language::English),
            "Unless the power returns in time, zendiloOS shuts down when the UPS reports its battery as low."
        );
        assert!(cut(&[("when", "low_battery")], Language::German).ends_with("als fast leer meldet."));
        let charge = [("when", "charge_below"), ("percent", "40"), ("charge", "87"), ("runtime", "25")];
        assert_eq!(
            cut(&charge, Language::English),
            "Unless the power returns in time, zendiloOS shuts down when the charge falls below 40 %. The battery \
             is at 87 % and lasts about 25 min."
        );
        assert!(
            cut(&charge, Language::German)
                .ends_with("unter 40 % fällt. Der Akku ist zu 87 % geladen und reicht für etwa 25 min.")
        );
        let minutes = [("when", "after_minutes"), ("minutes", "10"), ("charge", "87")];
        assert!(
            cut(&minutes, Language::English).ends_with("after 10 min on battery. The battery is at 87 %.")
        );
        assert!(
            cut(&minutes, Language::German)
                .ends_with("nach 10 min auf Akku herunter. Der Akku ist zu 87 % geladen.")
        );

        assert_eq!(
            body("ups_shutdown", &[("why", "battery")], Language::English),
            "The UPS's battery is almost empty."
        );
        assert_eq!(
            body("ups_shutdown", &[("why", "battery")], Language::German),
            "Der Akku der USV ist fast leer."
        );
        assert!(body("ups_shutdown", &[("why", "time")], Language::English).contains("Control panel → UPS"));
        assert!(body("ups_shutdown", &[("why", "time")], Language::German).contains("Systemsteuerung → USV"));
    }

    #[test]
    fn errors_are_counted_in_words() {
        for (errors, english, german) in [
            ("0", "No errors.", "Keine Fehler."),
            ("1", "One error was found.", "Ein Fehler wurde gefunden."),
            ("4", "4 errors were found.", "4 Fehler wurden gefunden."),
        ] {
            let rebuilt = notification("resilver_finished", &[("pool", "tank"), ("errors", errors)]);
            assert_eq!(message(&rebuilt, "nas", Language::English).body, english);
            assert_eq!(message(&rebuilt, "nas", Language::German).body, german);
        }
        let scrubbed = notification("scrub_finished", &[("pool", "tank"), ("errors", "1")]);
        assert_eq!(
            message(&scrubbed, "nas", Language::German).body,
            "Ein Fehler wurde gefunden und behoben."
        );
    }

    #[test]
    fn a_pools_state_is_worded_and_the_language_named() {
        for (state, english, german) in [
            ("degraded", "degraded", "beeinträchtigt"),
            ("faulted", "failed", "ausgefallen"),
            ("unavailable", "unavailable", "nicht verfügbar"),
            ("suspended", "suspended", "angehalten"),
            ("offline", "offline", "offline"),
            ("removed", "removed", "entfernt"),
            ("weird", "in an unknown state", "in einem unbekannten Zustand"),
        ] {
            assert_eq!((pool_state(state, false), pool_state(state, true)), (english, german));
        }
        for language in [Language::English, Language::German] {
            assert_eq!(Language::parse(language.as_str()), Some(language));
        }
        assert_eq!(Language::parse("fr"), None);
        assert_eq!(Language::default(), Language::English);
    }

    #[test]
    fn unknown_codes_still_say_what_happened() {
        let odd = notification("pool_on_fire", &[("pool", "tank")]);
        assert_eq!(
            message(&odd, "nas", Language::English),
            Message { title: "[nas] pool on fire".into(), body: "pool: tank".into() }
        );
    }
}
