//! Every sentence of the window, in both languages.

use crate::config::Language;
use crate::engine::connect::EndReason;
use crate::engine::share::StopReason;
use crate::key::KeyError;

macro_rules! texts {
    ($($name:ident: $english:literal, $french:literal;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum T { $($name),* }

        impl T {
            pub const ALL: &[T] = &[$(T::$name),*];

            pub fn get(self, language: Language) -> &'static str {
                match (self, language) {
                    $((T::$name, Language::English) => $english,
                      (T::$name, Language::French) => $french,)*
                }
            }
        }
    };
}

texts! {
    Share: "Share this PC", "Donner accès à ce PC";
    Connect: "Connect to a PC", "Accéder à un autre PC";
    Options: "Options", "Options";
    LanguageLabel: "Language", "Langue";
    NewKey: "New key for this PC", "Nouvelle clé pour ce PC";
    NewKeyTitle: "Replace this PC's key?", "Remplacer la clé de ce PC ?";
    NewKeyHint: "The PCs that allowed the current key will have to allow the new one.",
        "Les PC qui ont autorisé la clé actuelle devront autoriser la nouvelle.";
    NewKeyBusy: "Disconnect first.", "Déconnectez-vous d'abord.";
    Replace: "Replace", "Remplacer";
    Cancel: "Cancel", "Annuler";
    Back: "Back", "Retour";
    AllowedPcs: "Allowed PCs", "PC autorisés";
    NoAllowed: "None yet. Allow a PC to get the connection code.",
        "Aucun pour l'instant. Autorisez un PC pour obtenir le code.";
    AllowPc: "Allow a PC", "Autoriser un PC";
    PasteKey: "Paste its key here", "Collez sa clé ici";
    PasteKeyHint: "On the other PC: Connect to a PC, then Copy my key.",
        "Sur l'autre PC : Accéder à un autre PC, puis Copier ma clé.";
    NamePlaceholder: "Name", "Nom";
    OnlyThisTime: "Only this time", "Seulement cette fois";
    Allow: "Allow", "Autoriser";
    ThisTime: "this time", "cette fois";
    Remembered: "remembered", "retenu";
    Revoke: "Revoke", "Révoquer";
    RevokeHint: "This PC is forgotten and cut off at once. To come back, its key will be needed again.",
        "Ce PC est oublié et coupé aussitôt. Pour revenir, il faudra de nouveau sa clé.";
    KeyPrivate: "This is a private key: keep it secret. Paste the line given by Copy my key.",
        "C'est une clé privée : gardez-la secrète. Collez la ligne donnée par Copier ma clé.";
    KeyOther: "This kind of key is not supported. Use the one given by Copy my key.",
        "Ce type de clé n'est pas pris en charge. Utilisez celle donnée par Copier ma clé.";
    KeyMalformed: "This is not a complete key. Copy it again from the other PC.",
        "Cette clé est incomplète. Copiez-la de nouveau depuis l'autre PC.";
    ThatIsACode: "This is a connection code, not a key.",
        "C'est un code de connexion, pas une clé.";
    Code: "Connection code", "Code à transmettre";
    CodePreparing: "Preparing the code", "Préparation du code";
    Offline: "Varco's servers cannot be reached: no Internet access, or this network blocks them. The code will appear as soon as they answer.",
        "Les serveurs de Varco sont injoignables : pas d'accès à Internet, ou ce réseau les bloque. Le code apparaîtra dès qu'ils répondront.";
    Blocked: "This PC has network access, but something blocks Varco's servers: a DNS filter, a firewall, or a wrong clock on this PC. To allow: *.iroh.link.",
        "Ce PC a du réseau, mais quelque chose bloque les serveurs de Varco : un filtre DNS, un pare-feu, ou l'horloge de ce PC mal réglée. À autoriser : *.iroh.link.";
    Copy: "Copy", "Copier";
    Copied: "Copied", "Copié";
    Rights: "Rights", "Droits";
    Standard: "Standard user", "Utilisateur standard";
    Administrator: "Administrator", "Administrateur";
    RunAsAdministrator: "Run as administrator", "Passer en administrateur";
    ElevateTitle: "Restart the sharing as administrator?", "Relancer l'accès en administrateur ?";
    ElevateHint: "The connected PC will be cut off and will need the new code.",
        "Le PC connecté sera coupé et devra utiliser le nouveau code.";
    Continue: "Continue", "Continuer";
    NoPassword: "This PC cannot ask for the password here. Start Varco with sudo instead.",
        "Ce PC ne peut pas demander le mot de passe ici. Lancez plutôt Varco avec sudo.";
    Connected: "Connected", "Connecté";
    StopSharing: "Stop sharing", "Couper l'accès";
    StopTitle: "Stop sharing this PC?", "Couper l'accès à ce PC ?";
    StopHint: "A PC is connected. Its running commands will be stopped.",
        "Un PC est connecté. Ses commandes en cours seront arrêtées.";
    Terminal: "Interactive terminal", "Terminal interactif";
    ShareAgain: "Share again", "Redonner accès";
    StoppedIdle: "Sharing stopped after 2 hours without activity.",
        "L'accès a été coupé après 2 heures sans activité.";
    Stopped: "Sharing is stopped.", "L'accès est coupé.";
    MyKey: "This PC's key", "Clé de ce PC";
    MyKeyHint: "To paste once on the other PC, under Allow a PC.",
        "À coller une seule fois sur l'autre PC, dans Autoriser un PC.";
    CopyMyKey: "Copy my key", "Copier ma clé";
    PasteCode: "Paste the other PC's code", "Collez le code de l'autre PC";
    ConnectButton: "Connect", "Se connecter";
    Connecting: "Connecting", "Connexion";
    BadCode: "This code is incomplete. Copy it again from the other PC.",
        "Ce code est incomplet. Copiez-le de nouveau depuis l'autre PC.";
    ThatIsAKey: "This is a key, not a connection code.",
        "C'est une clé, pas un code de connexion.";
    NotAllowed: "This PC is not allowed there yet. Copy your key and have it added on the other PC.",
        "Ce PC n'y est pas encore autorisé. Copiez votre clé et faites-la ajouter sur l'autre PC.";
    CutOff: "The other PC no longer allows this one.", "L'autre PC n'autorise plus celui-ci.";
    Unreachable: "The other PC does not answer. Check that it is still sharing, and that this is its current code.",
        "L'autre PC ne répond pas. Vérifiez qu'il donne toujours accès et que c'est bien son code actuel.";
    OtherStopped: "The other PC stopped sharing.", "L'autre PC a coupé l'accès.";
    Retrying: "Connection lost, trying again", "Connexion perdue, nouvel essai";
    CopyPrompt: "Copy AI prompt", "Copier la consigne pour l'IA";
    Disconnect: "Disconnect", "Déconnecter";
    Dismiss: "Dismiss", "Fermer";
    NoSsh: "The ssh command is missing on this PC. Install the OpenSSH client, then start Varco again.",
        "La commande ssh manque sur ce PC. Installez le client OpenSSH, puis relancez Varco.";
    IncludeTitle: "Add a line to your SSH settings?", "Ajouter une ligne à vos réglages SSH ?";
    IncludeHint: "It lets you reach the PC by its name. The current file is kept as config.before-varco.",
        "Elle permet de joindre le PC par son nom. Le fichier actuel est conservé sous config.before-varco.";
    Add: "Add and connect", "Ajouter et se connecter";
    CloseTitle: "Close Varco?", "Fermer Varco ?";
    CloseHint: "The open connections will be cut.", "Les connexions ouvertes seront coupées.";
    Close: "Close", "Fermer";
    Minimize: "Minimize", "Réduire";
}

pub fn key_error(error: &KeyError) -> T {
    match error {
        KeyError::Private => T::KeyPrivate,
        KeyError::NotEd25519 => T::KeyOther,
        KeyError::Malformed => T::KeyMalformed,
    }
}

/// None when there is nothing to say: the person did it.
pub fn end_reason(reason: &EndReason, was_connected: bool, language: Language) -> Option<String> {
    let text = match reason {
        EndReason::ByUser => return None,
        EndReason::Failed(e) => return Some(e.clone()),
        EndReason::NotAllowed if was_connected => T::CutOff,
        EndReason::NotAllowed => T::NotAllowed,
        EndReason::Unreachable => T::Unreachable,
        EndReason::Stopped => T::OtherStopped,
    };
    Some(text.get(language).into())
}

pub fn stop_reason(reason: &StopReason, language: Language) -> String {
    match reason {
        StopReason::Asked => T::Stopped.get(language).into(),
        StopReason::Idle => T::StoppedIdle.get(language).into(),
        StopReason::Failed(e) => e.clone(),
    }
}

pub fn commands_run(count: usize, language: Language) -> String {
    let (one, many) = match language {
        Language::English => ("command run", "commands run"),
        Language::French => ("commande exécutée", "commandes exécutées"),
    };
    format!("{count} {}", if count > 1 { many } else { one })
}

pub fn open_connections(count: usize, language: Language) -> String {
    let (one, many) = match language {
        Language::English => ("open connection", "open connections"),
        Language::French => ("connexion ouverte", "connexions ouvertes"),
    };
    format!("{count} {}", if count > 1 { many } else { one })
}

pub fn revoke_title(name: &str, language: Language) -> String {
    match language {
        Language::English => format!("Revoke {name}?"),
        Language::French => format!("Révoquer {name} ?"),
    }
}

/// « for 4 min, last activity at 20:14:07 »
pub fn connected_since(minutes: u64, last: Option<&str>, language: Language) -> String {
    let since = match minutes {
        0..60 => format!("{minutes} min"),
        _ => format!("{} h {:02}", minutes / 60, minutes % 60),
    };
    match (language, last) {
        (Language::English, Some(last)) => format!("for {since}, last activity at {last}"),
        (Language::French, Some(last)) => format!("depuis {since}, dernière activité à {last}"),
        (Language::English, None) => format!("for {since}"),
        (Language::French, None) => format!("depuis {since}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_technical_word_reaches_the_screen() {
        for text in T::ALL {
            for language in [Language::English, Language::French] {
                let text = text.get(language).to_lowercase();
                for word in ["endpoint", "relay", "relais", "public key", "clé publique"] {
                    assert!(!text.contains(word), "{text}");
                }
                assert!(
                    !text
                        .split(|c: char| !c.is_alphabetic())
                        .any(|w| w == "port")
                );
            }
        }
    }

    /// The owner of the shared PC sees the window too: only the button of the other side,
    /// once connected, may speak of AI.
    #[test]
    fn ai_is_not_mentioned_to_the_owner_of_the_shared_pc() {
        for text in T::ALL.iter().filter(|text| **text != T::CopyPrompt) {
            for language in [Language::English, Language::French] {
                let words = text.get(language).to_lowercase();
                let mut words = words.split(|c: char| !c.is_alphabetic());
                assert!(
                    !words.any(|w| ["ai", "ia", "agent"].contains(&w)),
                    "{text:?}"
                );
            }
        }
    }

    #[test]
    fn both_languages_are_there() {
        let same = [T::Options];
        for text in T::ALL.iter().filter(|text| !same.contains(text)) {
            let (en, fr) = (text.get(Language::English), text.get(Language::French));
            assert!(!en.is_empty() && !fr.is_empty() && en != fr, "{text:?}");
        }
    }

    #[test]
    fn counts_agree() {
        assert_eq!(commands_run(1, Language::English), "1 command run");
        assert_eq!(commands_run(12, Language::French), "12 commandes exécutées");
        let since = connected_since(125, Some("20:14:07"), Language::English);
        assert_eq!(since, "for 2 h 05, last activity at 20:14:07");
    }
}
