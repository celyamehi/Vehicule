//! Temps réel (section 9), comme `temps-reel/passerelle.ts` et `diffusion.ts` : serveur
//! Socket.IO sur `/socket.io`. Le client s'authentifie avec son jeton d'accès
//! (`auth: { jeton }`) et rejoint ses canaux `utilisateur:{id}` et `agence:{id}`.

use serde_json::{Value, json};
use socketioxide::SocketIo;
use socketioxide::extract::{SocketRef, TryData};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

use crate::auth::garde::utilisateur_depuis_jeton;
use crate::etat::Etat;

/// Accès au serveur Socket.IO, branché au montage de l'application.
#[derive(Clone, Default)]
pub struct Diffusion(Arc<OnceLock<SocketIo>>);

impl Diffusion {
    fn emettre(&self, canal: String, evenement: &'static str, donnees: Value) {
        let Some(io) = self.0.get().cloned() else {
            tracing::debug!("(pas de serveur) {canal} {evenement}");
            return;
        };
        tokio::spawn(async move {
            if let Err(e) = io.to(canal).emit(evenement, &donnees).await {
                tracing::debug!("diffusion {evenement} : {e}");
            }
        });
    }
}

/// Événement vers les membres d'une agence.
pub fn vers_agence(etat: &Etat, agence: Uuid, evenement: &'static str, donnees: Value) {
    etat.diffusion.emettre(format!("agence:{agence}"), evenement, donnees);
}

/// Événement vers un utilisateur (toutes ses connexions).
pub fn vers_utilisateur(etat: &Etat, utilisateur: Uuid, evenement: &'static str, donnees: Value) {
    etat.diffusion.emettre(format!("utilisateur:{utilisateur}"), evenement, donnees);
}

/// Canaux d'un utilisateur authentifié par son jeton.
async fn canaux(etat: &Etat, jeton: Option<&str>) -> Option<Vec<String>> {
    let u = utilisateur_depuis_jeton(etat, jeton?).await.ok()?;
    let agences: Vec<Uuid> = sqlx::query_scalar(
        "SELECT agence_id FROM membres_agence WHERE utilisateur_id = $1 AND actif",
    )
    .bind(u.id)
    .fetch_all(&etat.db)
    .await
    .ok()?;
    let mut c = vec![format!("utilisateur:{}", u.id)];
    c.extend(agences.into_iter().map(|a| format!("agence:{a}")));
    Some(c)
}

/// Couche Socket.IO à poser sur l'application.
pub fn couche(etat: &Etat) -> socketioxide::layer::SocketIoLayer {
    let (couche, io) = SocketIo::builder().req_path("/socket.io").build_layer();
    let pour_connexion = etat.clone();
    io.ns("/", async move |socket: SocketRef, TryData(auth): TryData<Value>| {
        let jeton = auth.ok().and_then(|a| a["jeton"].as_str().map(String::from));
        match canaux(&pour_connexion, jeton.as_deref()).await {
            Some(c) => {
                socket.join(c.clone());
                let _ = socket.emit("connecte", &json!({ "canaux": c }));
            }
            None => {
                let _ = socket.emit("erreur", &json!({ "code": "NON_AUTHENTIFIE" }));
                let _ = socket.disconnect();
            }
        }
    });
    let _ = etat.diffusion.0.set(io);
    couche
}
