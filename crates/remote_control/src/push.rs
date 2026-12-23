use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use web_push_native::WebPushBuilder;

use crate::{ConversationStatus, ConversationSummary};
use web_push_native::p256::ecdsa::signature::Signer as _;
use web_push_native::p256::ecdsa::{Signature, SigningKey};
use web_push_native::p256::elliptic_curve::Generate as _;

/// Push services need a contact for the sender: the public repository of this fork, so no
/// personal address leaves the machine.
const VAPID_SUBJECT: &str = "https://github.com/GiuseNi/zed";
/// A notification nobody received within an hour is no longer worth showing.
const TIME_TO_LIVE: Duration = Duration::from_secs(60 * 60);
/// RFC 8292 allows at most 24 hours.
const VAPID_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_SUBSCRIPTIONS: usize = 16;
/// Shorter turns end while the user is still looking, so they are not worth a notification.
const LONG_TURN: Duration = Duration::from_secs(30);
/// RFC 8030 limits the Topic header to 32 characters of the URL-safe base64 alphabet.
const TOPIC_CHARS: usize = 32;

/// What a notification says. The phone shows `title` and `body`, and opens the conversation
/// with `conversation_id` when tapped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PushNotification {
    pub conversation_id: String,
    pub title: String,
    pub body: String,
}

struct WatchedConversation {
    status: ConversationStatus,
    turn_started_at: Option<Instant>,
}

/// Turns status changes into notifications: a permission request, a question, an error, or
/// the end of a turn that lasted at least [`LONG_TURN`]. Conversations seen for the first time
/// never notify, so starting Zed does not send a burst.
#[derive(Default)]
pub struct NotificationWatcher {
    conversations: HashMap<String, WatchedConversation>,
}

impl NotificationWatcher {
    pub fn observe(
        &mut self,
        summaries: &[ConversationSummary],
        now: Instant,
    ) -> Vec<PushNotification> {
        let mut notifications = Vec::new();
        let mut conversations = HashMap::with_capacity(summaries.len());
        for summary in summaries {
            let previous = self.conversations.remove(&summary.id);
            let busy = matches!(
                summary.status,
                ConversationStatus::Working
                    | ConversationStatus::WaitingForPermission
                    | ConversationStatus::WaitingForInput
            );
            let turn_started_at = busy.then(|| {
                previous
                    .as_ref()
                    .and_then(|previous| previous.turn_started_at)
                    .unwrap_or(now)
            });
            if let Some(previous) = previous
                && previous.status != summary.status
            {
                let body = match summary.status {
                    ConversationStatus::WaitingForPermission => Some("Chiede un permesso"),
                    ConversationStatus::WaitingForInput => Some("Ti fa una domanda"),
                    ConversationStatus::Error => Some("Si è fermata con un errore"),
                    ConversationStatus::Idle => previous
                        .turn_started_at
                        .filter(|started_at| {
                            now.saturating_duration_since(*started_at) >= LONG_TURN
                        })
                        .map(|_| "Ha finito"),
                    ConversationStatus::Working => None,
                };
                if let Some(body) = body {
                    notifications.push(PushNotification {
                        conversation_id: summary.id.clone(),
                        title: format!("Zed · {}", summary.title),
                        body: body.to_string(),
                    });
                }
            }
            conversations.insert(
                summary.id.clone(),
                WatchedConversation {
                    status: summary.status,
                    turn_started_at,
                },
            );
        }
        self.conversations = conversations;
        notifications
    }
}

/// An encrypted, signed request ready to be sent to the push service of one phone.
pub struct PushDelivery {
    pub endpoint: String,
    pub request: http::Request<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredSubscription {
    token_sha256: String,
    /// The browser's `PushSubscription.toJSON()`, kept as sent.
    subscription: serde_json::Value,
}

#[derive(Default, Serialize, Deserialize)]
struct SubscriptionFile {
    subscriptions: Vec<StoredSubscription>,
}

#[derive(Serialize, Deserialize)]
struct KeyFile {
    private_key: String,
}

/// The server's signing key and the phones that asked for notifications.
pub struct PushNotifications {
    subscriptions_path: PathBuf,
    signing_key: SigningKey,
    public_key: String,
    subscriptions: Mutex<Vec<StoredSubscription>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn endpoint_of(subscription: &serde_json::Value) -> Option<&str> {
    subscription
        .get("endpoint")
        .and_then(serde_json::Value::as_str)
}

impl PushNotifications {
    pub fn load(directory: &Path) -> Result<Self> {
        let key_path = directory.join("chiave_notifiche.json");
        let signing_key = match std::fs::read(&key_path) {
            Ok(bytes) => {
                let file: KeyFile = serde_json::from_slice(&bytes)
                    .with_context(|| format!("invalid push key at {}", key_path.display()))?;
                let private_key = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(file.private_key.as_bytes())
                    .with_context(|| format!("invalid push key at {}", key_path.display()))?;
                SigningKey::from_slice(&private_key)
                    .map_err(|error| anyhow::anyhow!("invalid push key: {error}"))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let signing_key = SigningKey::generate();
                let file = KeyFile {
                    private_key: encode(&signing_key.to_bytes()),
                };
                crate::write_atomically(&key_path, &serde_json::to_vec_pretty(&file)?)?;
                signing_key
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to read {}", key_path.display()));
            }
        };
        let public_key = encode(signing_key.verifying_key().to_sec1_point(false).as_bytes());

        let subscriptions_path = directory.join("notifiche.json");
        let subscriptions = match std::fs::read(&subscriptions_path) {
            Ok(bytes) => {
                serde_json::from_slice::<SubscriptionFile>(&bytes)
                    .with_context(|| {
                        format!("invalid subscriptions at {}", subscriptions_path.display())
                    })?
                    .subscriptions
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to read {}", subscriptions_path.display()));
            }
        };

        Ok(Self {
            subscriptions_path,
            signing_key,
            public_key,
            subscriptions: Mutex::new(subscriptions),
        })
    }

    /// The `applicationServerKey` the page passes to `pushManager.subscribe`.
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    pub fn has_subscriptions(&self) -> bool {
        !lock(&self.subscriptions).is_empty()
    }

    /// Stores the subscription of the device signed in with `token`, replacing its previous one.
    pub fn subscribe(&self, token: &str, subscription: serde_json::Value) -> Result<(), String> {
        let endpoint = endpoint_of(&subscription)
            .ok_or_else(|| "Iscrizione non valida.".to_string())?
            .to_string();
        if !endpoint.starts_with("https://") {
            return Err("Iscrizione non valida.".to_string());
        }
        serde_json::from_value::<WebPushBuilder>(subscription.clone())
            .map_err(|_| "Iscrizione non valida.".to_string())?;

        let token_sha256 = crate::pairing::token_hash(token);
        let mut subscriptions = lock(&self.subscriptions);
        let previous = subscriptions.clone();
        subscriptions.retain(|stored| {
            stored.token_sha256 != token_sha256
                && endpoint_of(&stored.subscription) != Some(endpoint.as_str())
        });
        if subscriptions.len() >= MAX_SUBSCRIPTIONS {
            *subscriptions = previous;
            return Err("Troppi dispositivi iscritti alle notifiche.".to_string());
        }
        subscriptions.push(StoredSubscription {
            token_sha256,
            subscription,
        });
        if let Err(error) = save(&self.subscriptions_path, &subscriptions) {
            log::error!("remote control: {error:#}");
            *subscriptions = previous;
            return Err("Zed non è riuscito a salvare l'iscrizione.".to_string());
        }
        Ok(())
    }

    pub fn unsubscribe(&self, token: &str) -> Result<()> {
        let token_sha256 = crate::pairing::token_hash(token);
        self.remove_where(|stored| stored.token_sha256 == token_sha256)
    }

    /// Drops a subscription the push service reported as gone.
    pub fn remove_endpoint(&self, endpoint: &str) -> Result<()> {
        self.remove_where(|stored| endpoint_of(&stored.subscription) == Some(endpoint))
    }

    pub fn remove_all(&self) -> Result<()> {
        self.remove_where(|_| true)
    }

    fn remove_where(
        &self,
        mut should_remove: impl FnMut(&StoredSubscription) -> bool,
    ) -> Result<()> {
        let mut subscriptions = lock(&self.subscriptions);
        let before = subscriptions.len();
        subscriptions.retain(|stored| !should_remove(stored));
        if subscriptions.len() == before {
            return Ok(());
        }
        save(&self.subscriptions_path, &subscriptions)
    }

    /// One request per subscribed phone. Subscriptions that can no longer be read are skipped.
    pub fn deliveries(&self, notification: &PushNotification) -> Vec<PushDelivery> {
        let payload = match serde_json::to_vec(notification) {
            Ok(payload) => payload,
            Err(error) => {
                log::error!("remote control: failed to encode a notification: {error}");
                return Vec::new();
            }
        };
        let topic = topic(&notification.conversation_id);
        let subscriptions = lock(&self.subscriptions).clone();
        subscriptions
            .into_iter()
            .filter_map(|stored| {
                let endpoint = endpoint_of(&stored.subscription)?.to_string();
                let builder = serde_json::from_value::<WebPushBuilder>(stored.subscription)
                    .map_err(|error| {
                        log::error!("remote control: unreadable push subscription: {error}")
                    })
                    .ok()?
                    .with_valid_duration(TIME_TO_LIVE);
                let mut request = builder
                    .build(payload.clone())
                    .map_err(|error| {
                        log::error!("remote control: failed to build a notification: {error}")
                    })
                    .ok()?;
                let authorization = self
                    .vapid_authorization(request.uri())
                    .map_err(|error| log::error!("remote control: {error:#}"))
                    .ok()?;
                let headers = request.headers_mut();
                headers.insert(http::header::AUTHORIZATION, authorization);
                headers.insert("Urgency", http::HeaderValue::from_static("high"));
                match http::HeaderValue::from_str(&topic) {
                    Ok(value) => {
                        headers.insert("Topic", value);
                    }
                    Err(error) => log::error!("remote control: invalid push topic: {error}"),
                }
                Some(PushDelivery { endpoint, request })
            })
            .collect()
    }
}

impl PushNotifications {
    /// The RFC 8292 `Authorization` header: an ES256 JWT for the push service's origin,
    /// plus the public key the phone subscribed with.
    fn vapid_authorization(&self, endpoint: &http::Uri) -> Result<http::HeaderValue> {
        let scheme = endpoint
            .scheme_str()
            .context("push endpoint without a scheme")?;
        let host = endpoint.host().context("push endpoint without a host")?;
        let expires_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock before 1970")?
            .saturating_add(VAPID_LIFETIME)
            .as_secs();
        let header = encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = encode(&serde_json::to_vec(&serde_json::json!({
            "aud": format!("{scheme}://{host}"),
            "exp": expires_at,
            "sub": VAPID_SUBJECT,
        }))?);
        let signed_part = format!("{header}.{claims}");
        let signature: Signature = self.signing_key.sign(signed_part.as_bytes());
        let token = format!("{signed_part}.{}", encode(&signature.to_bytes()));
        Ok(http::HeaderValue::from_str(&format!(
            "vapid t={token}, k={}",
            self.public_key
        ))?)
    }
}

/// A newer notification for the same conversation replaces the older one still waiting at the
/// push service.
fn topic(conversation_id: &str) -> String {
    let mut topic = encode(&Sha256::digest(conversation_id.as_bytes()));
    topic.truncate(TOPIC_CHARS);
    topic
}

fn save(path: &Path, subscriptions: &[StoredSubscription]) -> Result<()> {
    let file = SubscriptionFile {
        subscriptions: subscriptions.to_vec(),
    };
    crate::write_atomically(path, &serde_json::to_vec_pretty(&file)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use web_push_native::p256;
    use web_push_native::p256::ecdsa::VerifyingKey;
    use web_push_native::p256::ecdsa::signature::Verifier as _;
    use web_push_native::p256::elliptic_curve::sec1::ToSec1Point as _;

    fn temporary_directory(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("remote_control_push_{name}_{}", std::process::id()));
        std::fs::remove_dir_all(&directory).ok();
        directory
    }

    fn phone(endpoint: &str) -> (p256::SecretKey, [u8; 16], serde_json::Value) {
        let secret = p256::SecretKey::generate();
        let auth = [7u8; 16];
        let subscription = serde_json::json!({
            "endpoint": endpoint,
            "expirationTime": null,
            "keys": {
                "p256dh": encode(secret.public_key().as_affine().to_sec1_point(false).as_bytes()),
                "auth": encode(&auth),
            },
        });
        (secret, auth, subscription)
    }

    #[test]
    fn notifications_reach_subscribed_phones_encrypted() -> Result<()> {
        let directory = temporary_directory("deliver");
        let push = PushNotifications::load(&directory)?;
        let (secret, auth, subscription) = phone("https://web.push.apple.com/abc");
        push.subscribe("token-uno", subscription)
            .map_err(anyhow::Error::msg)?;

        let notification = PushNotification {
            conversation_id: "sessione/1".to_string(),
            title: "Zed · Correggi il login".to_string(),
            body: "Chiede un permesso".to_string(),
        };
        let deliveries = push.deliveries(&notification);
        assert_eq!(deliveries.len(), 1);
        let delivery = &deliveries[0];
        assert_eq!(delivery.endpoint, "https://web.push.apple.com/abc");
        let headers = delivery.request.headers();
        let authorization = headers
            .get("Authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        assert!(authorization.ends_with(&format!(", k={}", push.public_key())));
        let token = authorization
            .strip_prefix("vapid t=")
            .and_then(|rest| rest.split(", k=").next())
            .unwrap_or_default();
        let (signed_part, signature) = token.rsplit_once('.').unwrap_or_default();
        let claims = signed_part.split('.').nth(1).unwrap_or_default();
        let claims: serde_json::Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims)?,
        )?;
        assert_eq!(claims["aud"], "https://web.push.apple.com");
        assert_eq!(claims["sub"], VAPID_SUBJECT);
        let public_key =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(push.public_key())?;
        let signature = Signature::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(signature)?,
        )?;
        VerifyingKey::from_sec1_bytes(&public_key)?.verify(signed_part.as_bytes(), &signature)?;
        assert_eq!(
            headers.get("Topic").map(|value| value.len()),
            Some(TOPIC_CHARS)
        );
        assert_eq!(
            headers.get("Urgency").and_then(|value| value.to_str().ok()),
            Some("high")
        );

        let plaintext = web_push_native::decrypt(delivery.request.body().clone(), &secret, &auth)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let decoded: serde_json::Value = serde_json::from_slice(&plaintext)?;
        assert_eq!(decoded["title"], "Zed · Correggi il login");
        assert_eq!(decoded["conversation_id"], "sessione/1");
        Ok(())
    }

    #[test]
    fn subscriptions_and_key_survive_a_restart() -> Result<()> {
        let directory = temporary_directory("restart");
        let push = PushNotifications::load(&directory)?;
        let public_key = push.public_key().to_string();
        push.subscribe("token-uno", phone("https://web.push.apple.com/uno").2)
            .map_err(anyhow::Error::msg)?;
        // A device that subscribes again replaces its own subscription.
        push.subscribe("token-uno", phone("https://web.push.apple.com/due").2)
            .map_err(anyhow::Error::msg)?;
        push.subscribe("token-tre", phone("https://web.push.apple.com/tre").2)
            .map_err(anyhow::Error::msg)?;
        drop(push);

        let push = PushNotifications::load(&directory)?;
        assert_eq!(push.public_key(), public_key);
        let notification = PushNotification {
            conversation_id: "c".to_string(),
            title: "t".to_string(),
            body: "b".to_string(),
        };
        let mut endpoints: Vec<String> = push
            .deliveries(&notification)
            .into_iter()
            .map(|delivery| delivery.endpoint)
            .collect();
        endpoints.sort();
        assert_eq!(
            endpoints,
            vec![
                "https://web.push.apple.com/due".to_string(),
                "https://web.push.apple.com/tre".to_string(),
            ]
        );

        push.remove_endpoint("https://web.push.apple.com/tre")?;
        push.unsubscribe("token-uno")?;
        assert!(!push.has_subscriptions());
        Ok(())
    }

    fn summary(id: &str, status: ConversationStatus) -> ConversationSummary {
        ConversationSummary {
            id: id.to_string(),
            title: "Correggi il login".to_string(),
            project: "zed".to_string(),
            status,
            permission: None,
            input: None,
        }
    }

    #[test]
    fn status_changes_become_notifications() {
        use ConversationStatus::*;
        let mut watcher = NotificationWatcher::default();
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let bodies = |notifications: Vec<PushNotification>| -> Vec<String> {
            notifications
                .into_iter()
                .map(|notification| notification.body)
                .collect()
        };

        // First sight never notifies, even when already waiting.
        assert!(
            watcher
                .observe(
                    &[summary("a", WaitingForPermission), summary("b", Idle)],
                    at(0)
                )
                .is_empty()
        );

        let notifications = watcher.observe(&[summary("a", Working), summary("b", Working)], at(1));
        assert!(notifications.is_empty());

        let notifications = watcher.observe(
            &[summary("a", Working), summary("b", WaitingForInput)],
            at(5),
        );
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].conversation_id, "b");
        assert_eq!(notifications[0].title, "Zed · Correggi il login");
        assert_eq!(notifications[0].body, "Ti fa una domanda");

        // Unchanged status: nothing new.
        assert!(
            watcher
                .observe(
                    &[summary("a", Working), summary("b", WaitingForInput)],
                    at(6)
                )
                .is_empty()
        );

        // "a" has been busy since second 0, "b" since second 1: both turns are long, and the
        // time spent waiting for an answer counts.
        assert_eq!(
            bodies(watcher.observe(&[summary("a", Idle), summary("b", Working)], at(40))),
            vec!["Ha finito"]
        );
        assert_eq!(
            bodies(watcher.observe(&[summary("a", Idle), summary("b", Error)], at(41))),
            vec!["Si è fermata con un errore"]
        );

        // A short turn ends quietly.
        watcher.observe(&[summary("a", Working)], at(50));
        assert!(watcher.observe(&[summary("a", Idle)], at(55)).is_empty());

        // A conversation that disappears and comes back counts as new.
        watcher.observe(&[], at(60));
        assert!(
            watcher
                .observe(&[summary("a", WaitingForPermission)], at(61))
                .is_empty()
        );
    }

    #[test]
    fn rejects_subscriptions_that_are_not_https() -> Result<()> {
        let directory = temporary_directory("reject");
        let push = PushNotifications::load(&directory)?;
        assert!(
            push.subscribe("token", phone("http://example.com/x").2)
                .is_err()
        );
        assert!(
            push.subscribe("token", serde_json::json!({"endpoint": "https://x"}))
                .is_err()
        );
        assert!(!push.has_subscriptions());
        Ok(())
    }
}
