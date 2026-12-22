use std::sync::{Arc, mpsc};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use parking_lot::Mutex;
use ring::rand::SecureRandom;
use ring::signature::KeyPair;
use ring::{aead, agreement, hkdf, rand, signature};
use serde::Deserialize;
use ureq::http::Uri;
use vms_domain::{CredentialRef, VmsError, VmsResult};
use vms_security::{DeviceCredential, SecretStore};
use zeroize::Zeroizing;

use crate::api::ApiError;

const SIGNING: &signature::EcdsaSigningAlgorithm = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
const RECORD_SIZE: u32 = 4096;
const MAX_PAYLOAD: usize = 3993;
const MAX_SUBSCRIPTIONS: usize = 8;
const QUEUE_CAPACITY: usize = 512;
pub(crate) type Subscriptions = Arc<Mutex<Vec<Arc<Subscription>>>>;

#[derive(Deserialize)]
pub(crate) struct SubscriptionInput {
    pub endpoint: String,
    keys: Keys,
}

#[derive(Deserialize)]
struct Keys {
    p256dh: String,
    auth: String,
}

pub(crate) struct Subscription {
    endpoint: Uri,
    audience: String,
    public: [u8; 65],
    auth: [u8; 16],
}

impl Subscription {
    fn parse(input: SubscriptionInput) -> Option<Self> {
        let endpoint: Uri = input.endpoint.parse().ok()?;
        let host = endpoint.host()?.to_ascii_lowercase();
        if input.endpoint.len() > 4096
            || endpoint.scheme_str() != Some("https")
            || endpoint.port().is_some() && endpoint.port_u16() != Some(443)
            || endpoint.authority()?.as_str().contains('@')
            || input.endpoint.contains('#')
            || !matches!(
                host.as_str(),
                "fcm.googleapis.com"
                    | "updates.push.services.mozilla.com"
                    | "web.push.apple.com"
                    | "android.googleapis.com"
            ) && !host.ends_with(".notify.windows.com")
        {
            return None;
        }
        let public: [u8; 65] = BASE64.decode(input.keys.p256dh).ok()?.try_into().ok()?;
        let auth = BASE64.decode(input.keys.auth).ok()?.try_into().ok()?;
        let rng = rand::SystemRandom::new();
        let check = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).ok()?;
        agreement::agree_ephemeral(
            check,
            &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, public),
            |_| (),
        )
        .ok()?;
        Some(Self {
            endpoint,
            audience: format!("https://{host}"),
            public,
            auth,
        })
    }
}

pub(crate) fn subscribe(
    subscriptions: &Subscriptions,
    input: SubscriptionInput,
) -> Result<(), ApiError> {
    let subscription = Arc::new(Subscription::parse(input).ok_or(ApiError::invalid(
        "Invalid or unsupported Web Push subscription.",
    ))?);
    let mut subscriptions = subscriptions.lock();
    if let Some(previous) = subscriptions
        .iter_mut()
        .find(|sub| sub.endpoint == subscription.endpoint)
    {
        *previous = subscription;
    } else if subscriptions.len() < MAX_SUBSCRIPTIONS {
        subscriptions.push(subscription);
    } else {
        return Err(ApiError::new(
            409,
            "Too many browser subscriptions for this session.",
        ));
    }
    Ok(())
}

pub(crate) fn unsubscribe(subscriptions: &Subscriptions, endpoint: &str) {
    if let Ok(endpoint) = endpoint.parse::<Uri>() {
        subscriptions.lock().retain(|sub| sub.endpoint != endpoint);
    }
}

pub(crate) fn subscribed(subscriptions: &Subscriptions, endpoint: &str) -> bool {
    endpoint.parse::<Uri>().is_ok_and(|endpoint| {
        subscriptions
            .lock()
            .iter()
            .any(|sub| sub.endpoint == endpoint)
    })
}

#[derive(Clone)]
pub(crate) struct Push {
    pub public_key: String,
    sender: mpsc::SyncSender<Job>,
}

struct Job {
    subscriptions: Subscriptions,
    targets: Vec<Arc<Subscription>>,
    payload: Vec<u8>,
}

fn vapid_key(
    store: &dyn SecretStore,
    rng: &rand::SystemRandom,
) -> VmsResult<signature::EcdsaKeyPair> {
    let key_ref = CredentialRef::from_raw(format!("{}gateway-vapid", CredentialRef::AUTH_PREFIX));
    let invalid_key = |_| VmsError::SecretStore("Invalid gateway VAPID key.".into());
    if let Some(secret) = store.get(&key_ref)? {
        let pkcs8 =
            Zeroizing::new(BASE64.decode(secret.password.expose()).map_err(|_| {
                VmsError::SecretStore("Invalid gateway VAPID key encoding.".into())
            })?);
        return signature::EcdsaKeyPair::from_pkcs8(SIGNING, &pkcs8, rng).map_err(invalid_key);
    }
    let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(SIGNING, rng)
        .map_err(|_| VmsError::Internal("Could not generate gateway VAPID key.".into()))?;
    let key =
        signature::EcdsaKeyPair::from_pkcs8(SIGNING, pkcs8.as_ref(), rng).map_err(invalid_key)?;
    store.put(
        &key_ref,
        &DeviceCredential::new("vapid", BASE64.encode(pkcs8.as_ref())),
    )?;
    Ok(key)
}

impl Push {
    pub(crate) fn new(store: &dyn SecretStore) -> VmsResult<Self> {
        let rng = rand::SystemRandom::new();
        let key = vapid_key(store, &rng)?;
        let public_key = BASE64.encode(key.public_key().as_ref());
        let token_key = public_key.clone();
        let (sender, receiver) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(8)))
            .build()
            .into();
        std::thread::Builder::new()
            .name("gateway-push".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    for subscription in job.targets {
                        if !job
                            .subscriptions
                            .lock()
                            .iter()
                            .any(|sub| Arc::ptr_eq(sub, &subscription))
                        {
                            continue;
                        }
                        match deliver(&agent, &rng, &key, &token_key, &subscription, &job.payload) {
                            Some(404 | 410) => job
                                .subscriptions
                                .lock()
                                .retain(|sub| !Arc::ptr_eq(sub, &subscription)),
                            Some(200..=299) => {}
                            status => tracing::debug!(?status, "Web Push delivery failed"),
                        }
                    }
                }
            })
            .map_err(|_| VmsError::Internal("Could not start gateway push worker.".into()))?;
        Ok(Self { public_key, sender })
    }

    pub(crate) fn enqueue(&self, subscriptions: &Subscriptions, payload: impl serde::Serialize) {
        let targets = subscriptions.lock().clone();
        if targets.is_empty() {
            return;
        }
        let Ok(payload) = serde_json::to_vec(&payload) else {
            return;
        };
        if let Err(mpsc::TrySendError::Full(_)) = self.sender.try_send(Job {
            subscriptions: subscriptions.clone(),
            targets,
            payload,
        }) {
            tracing::warn!(
                capacity = QUEUE_CAPACITY,
                "Web Push queue full; dropping job"
            );
        }
    }
}

fn authorization(
    rng: &rand::SystemRandom,
    signing_key: &signature::EcdsaKeyPair,
    public_key: &str,
    audience: &str,
) -> Option<String> {
    let header = BASE64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims =
        serde_json::json!({ "aud": audience, "exp": chrono::Utc::now().timestamp() + 12 * 3600 });
    let jwt = format!(
        "{header}.{}",
        BASE64.encode(serde_json::to_vec(&claims).ok()?)
    );
    let sig = signing_key.sign(rng, jwt.as_bytes()).ok()?;
    Some(format!(
        "vapid t={jwt}.{}, k={public_key}",
        BASE64.encode(sig.as_ref())
    ))
}

fn deliver(
    agent: &ureq::Agent,
    rng: &rand::SystemRandom,
    signing_key: &signature::EcdsaKeyPair,
    public_key: &str,
    subscription: &Subscription,
    payload: &[u8],
) -> Option<u16> {
    let token = authorization(rng, signing_key, public_key, &subscription.audience)?;
    let private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, rng).ok()?;
    let public = private.compute_public_key().ok()?;
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, subscription.public);
    let mut salt = [0; 16];
    rng.fill(&mut salt).ok()?;
    let body = agreement::agree_ephemeral(private, &peer, |shared| {
        encrypt(
            &subscription.auth,
            &salt,
            shared,
            &subscription.public,
            public.as_ref(),
            payload,
        )
    })
    .ok()??;
    let response = agent
        .post(subscription.endpoint.clone())
        .header("Authorization", token)
        .header("Content-Encoding", "aes128gcm")
        .header("Content-Type", "application/octet-stream")
        .header("TTL", "60")
        .send(body.as_slice())
        .ok()?;
    Some(response.status().as_u16())
}

struct Length(usize);
impl hkdf::KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand(prk: &hkdf::Prk, info: &[&[u8]], out: &mut [u8]) -> Option<()> {
    prk.expand(info, Length(out.len())).ok()?.fill(out).ok()
}

fn encrypt(
    auth: &[u8; 16],
    salt: &[u8; 16],
    shared: &[u8],
    receiver: &[u8],
    sender: &[u8],
    payload: &[u8],
) -> Option<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD {
        return None;
    }
    let secret = hkdf::Salt::new(hkdf::HKDF_SHA256, auth).extract(shared);
    let mut ikm = Zeroizing::new([0; 32]);
    expand(
        &secret,
        &[b"WebPush: info\0", receiver, sender],
        &mut ikm[..],
    )?;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm[..]);
    let mut cek = Zeroizing::new([0; 16]);
    let mut nonce = [0; 12];
    expand(&prk, &[b"Content-Encoding: aes128gcm\0"], &mut cek[..])?;
    expand(&prk, &[b"Content-Encoding: nonce\0"], &mut nonce)?;
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek[..]).ok()?);
    let mut record = payload.to_vec();
    record.push(2);
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::empty(),
        &mut record,
    )
    .ok()?;
    let mut body = salt.to_vec();
    body.extend(RECORD_SIZE.to_be_bytes());
    body.push(u8::try_from(sender.len()).ok()?);
    body.extend(sender);
    body.extend(record);
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_push_queue_warns_and_preserves_queued_jobs() {
        use tracing_subscriber::prelude::*;

        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let push = Push {
            public_key: String::new(),
            sender,
        };
        let subscriptions = Arc::new(Mutex::new(vec![Arc::new(Subscription {
            endpoint: "https://fcm.googleapis.com/push".parse().unwrap(),
            audience: "https://fcm.googleapis.com".into(),
            public: [0; 65],
            auth: [0; 16],
        })]));
        let journal = vms_diagnostics::Journal::default();
        let subscriber = tracing_subscriber::registry().with(journal.layer());
        tracing::subscriber::with_default(subscriber, || {
            for i in 0..=QUEUE_CAPACITY {
                push.enqueue(&subscriptions, i);
            }
        });
        let bundle = journal
            .bundle(vms_diagnostics::Service::Gateway, [], [])
            .unwrap();
        let logs: serde_json::Value = serde_json::from_slice(&bundle).unwrap();
        let logs = logs["logs"].as_array().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0]["level"], "WARN");
        let queued: Vec<usize> = receiver
            .try_iter()
            .map(|job| serde_json::from_slice(&job.payload).unwrap())
            .collect();
        assert_eq!(queued, (0..512).collect::<Vec<_>>());
    }

    #[test]
    fn rfc8291_appendix_a_ciphertext() {
        let decode = |s| BASE64.decode(s).unwrap();
        let body = encrypt(
            &decode("BTBZMqHH6r4Tts7J_aSIgg").try_into().unwrap(),
            &decode("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap(),
            &decode("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs"),
            &decode("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"),
            &decode("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"),
            &decode("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24"),
        ).unwrap();
        assert_eq!(
            &body[..86],
            decode(concat!(
                "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
                "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
            ))
        );
        assert_eq!(
            &body[86..],
            decode(concat!(
                "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrd",
                "irN6GcG7sFz1y1sqLgVi1VhjVkHsUoEs",
                "bI_0LpXMuGvnzQ",
            ))
        );
    }

    #[test]
    fn vapid_reuses_key_from_secret_store() {
        let store = vms_security::MemorySecretStore::default();
        let first = Push::new(&store).unwrap();
        let second = Push::new(&store).unwrap();
        assert_eq!(first.public_key, second.public_key);
        assert_ne!(
            first.public_key,
            Push::new(&vms_security::MemorySecretStore::default())
                .unwrap()
                .public_key
        );
    }
}
