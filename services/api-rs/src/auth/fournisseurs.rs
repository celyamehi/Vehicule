//! Intégrations externes isolées derrière une interface (règle du projet) : SMS (D2), e-mail et
//! vérification Google (D45). Les versions « console » servent au développement et aux tests.

use async_trait::async_trait;
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor, message::Mailbox,
    message::header::ContentType,
};
use std::{collections::VecDeque, sync::Mutex};

const MAX_GARDES: usize = 200;

// --------------------------------------------------------------------------------------------
// SMS
// --------------------------------------------------------------------------------------------

#[async_trait]
pub trait FournisseurSms: Send + Sync {
    async fn envoyer(&self, telephone: &str, message: &str) -> Result<(), String>;
}

/// SMS écrit dans les journaux et gardé en mémoire (aucun envoi réel).
#[derive(Default)]
pub struct SmsConsole {
    envoyes: Mutex<VecDeque<(String, String)>>,
}

impl SmsConsole {
    pub fn dernier_pour(&self, telephone: &str) -> Option<String> {
        let l = self.envoyes.lock().unwrap();
        l.iter().rev().find(|(t, _)| t == telephone).map(|(_, m)| m.clone())
    }
}

#[async_trait]
impl FournisseurSms for SmsConsole {
    async fn envoyer(&self, telephone: &str, message: &str) -> Result<(), String> {
        let mut l = self.envoyes.lock().unwrap();
        l.push_back((telephone.into(), message.into()));
        if l.len() > MAX_GARDES {
            l.pop_front();
        }
        tracing::info!(target: "sms", "→ {telephone} : {message}");
        Ok(())
    }
}

// --------------------------------------------------------------------------------------------
// E-mail
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct EmailEnvoye {
    pub destinataire: String,
    pub sujet: String,
    pub texte: String,
}

#[async_trait]
pub trait FournisseurEmail: Send + Sync {
    async fn envoyer(&self, destinataire: &str, sujet: &str, texte: &str) -> Result<(), String>;
}

/// E-mail écrit dans les journaux et gardé en mémoire (développement et tests).
#[derive(Default)]
pub struct EmailConsole {
    envoyes: Mutex<VecDeque<EmailEnvoye>>,
}

impl EmailConsole {
    pub fn dernier_pour(&self, destinataire: &str) -> Option<EmailEnvoye> {
        let d = destinataire.to_lowercase();
        let l = self.envoyes.lock().unwrap();
        l.iter().rev().find(|e| e.destinataire == d).cloned()
    }
}

#[async_trait]
impl FournisseurEmail for EmailConsole {
    async fn envoyer(&self, destinataire: &str, sujet: &str, texte: &str) -> Result<(), String> {
        let mut l = self.envoyes.lock().unwrap();
        l.push_back(EmailEnvoye {
            destinataire: destinataire.into(),
            sujet: sujet.into(),
            texte: texte.into(),
        });
        if l.len() > MAX_GARDES {
            l.pop_front();
        }
        tracing::info!(target: "email", "→ {destinataire} : {sujet}");
        Ok(())
    }
}

/// Envoi réel par SMTP (ex. smtps://identifiant:motdepasse@smtp-relay.brevo.com:465).
pub struct EmailSmtp {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    expediteur: Mailbox,
}

impl EmailSmtp {
    pub fn new(url: &str, expediteur: &str) -> Result<Self, String> {
        let transport = AsyncSmtpTransport::<Tokio1Executor>::from_url(url)
            .map_err(|e| format!("SMTP_URL invalide : {e}"))?
            .build();
        let expediteur =
            expediteur.parse().map_err(|e| format!("EMAIL_EXPEDITEUR invalide : {e}"))?;
        Ok(EmailSmtp { transport, expediteur })
    }
}

#[async_trait]
impl FournisseurEmail for EmailSmtp {
    async fn envoyer(&self, destinataire: &str, sujet: &str, texte: &str) -> Result<(), String> {
        let message = Message::builder()
            .from(self.expediteur.clone())
            .to(destinataire.parse().map_err(|e| format!("destinataire invalide : {e}"))?)
            .subject(sujet)
            .header(ContentType::TEXT_PLAIN)
            .body(texte.to_string())
            .map_err(|e| e.to_string())?;
        self.transport.send(message).await.map_err(|e| e.to_string())?;
        Ok(())
    }
}
