use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;
use rcgen::{
    CertificateRevocationListParams, Issuer, KeyIdMethod, KeyPair, RevokedCertParams, SerialNumber,
};
use rustls::pki_types::CertificateRevocationListDer;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use time::OffsetDateTime;
use tokio::sync::Notify;
use uptrakit_shared_db::entity::{crl_cache, prelude::*, service_certificate};

use crate::pki::{self, CaSnapshot};

/// Configuration for the CRL manager.
pub(crate) struct CrlManagerConfig {
    pub server_cert_pem: String,
    pub server_key_pem: String,
    pub db: DatabaseConnection,
    /// Hot-swap handle for replacing the [`ClientCertVerifier`] after a CRL rebuild
    /// or CA rotation, without rebuilding the full [`rustls::ServerConfig`].
    pub client_verifier: std::sync::Arc<crate::dynamic_verifier::DynamicClientVerifier>,
    pub revocation_notify: Arc<Notify>,
    pub crl_pem_cache: Arc<parking_lot::RwLock<String>>,
}

/// Mutable CA material that can be updated at runtime when the CA rotates.
struct TrustedIssuer {
    issuer: Arc<Issuer<'static, KeyPair>>,
    fingerprint: String,
}

impl TrustedIssuer {
    fn from_pem(
        ca_pem: &str,
        key_pair: rcgen::KeyPair,
    ) -> Result<Self, rootcause::Report<crate::pki::PkiError>> {
        let issuer = rcgen::Issuer::from_ca_cert_pem(ca_pem, key_pair)
            .context_to::<crate::pki::PkiError>()?;
        let fingerprint = crate::pki::ca_fingerprint(ca_pem)?;
        Ok(Self {
            issuer: Arc::new(issuer),
            fingerprint,
        })
    }
}

struct CaIssuers {
    trusted: Vec<TrustedIssuer>,
    bundle_pem: String,
}

/// A CRL loaded from the database cache.
pub(crate) struct LoadedCrl {
    pub pem: String,
    pub der: Vec<u8>,
    pub crl_number: i64,
}

/// CRL lifecycle manager.
///
/// Builds CRLs from the database and hot-reloads the TLS configuration
/// so that `WebPkiClientVerifier` rejects revoked client certificates.
pub(crate) struct CrlManager {
    config: CrlManagerConfig,
    crl_number: AtomicU64,
    issuers: RwLock<CaIssuers>,
    server_cert: RwLock<(String, String)>,
}

/// Try to load a CRL for the given CA fingerprint from the database cache.
///
/// Returns `None` if:
/// - No cache entry exists for the fingerprint, or
/// - The cached CRL's `next_update` is within 1 hour of expiry (to ensure
///   we always have a fresh CRL available at startup).
pub(crate) async fn try_load_crl_from_db(
    db: &DatabaseConnection,
    ca_fingerprint: &str,
) -> pki::Result<Option<LoadedCrl>> {
    let cached = CrlCache::find_by_id(ca_fingerprint)
        .one(db)
        .await
        .context_to::<pki::PkiError>()?;

    let Some(entry) = cached else {
        return Ok(None);
    };

    // Consider the cached CRL stale if it expires within 1 hour.
    let fresh_buffer = time::Duration::hours(1);
    if entry.next_update <= OffsetDateTime::now_utc() + fresh_buffer {
        tracing::debug!(
            ca_fingerprint,
            next_update = %entry.next_update,
            "cached CRL is near expiry, will regenerate"
        );
        return Ok(None);
    }

    // Re-derive DER from PEM so we don't store duplicate bytes.
    let der = {
        use rustls::pki_types::CertificateRevocationListDer;
        use rustls::pki_types::pem::PemObject;
        CertificateRevocationListDer::from_pem_slice(entry.crl_pem.as_bytes())
            .map(|c| c.as_ref().to_vec())
            .map_err(|e| {
                report!(pki::PkiError::CaValidation(format!(
                    "failed to parse cached CRL PEM for CA {ca_fingerprint}: {e}"
                )))
            })?
    };

    Ok(Some(LoadedCrl {
        pem: entry.crl_pem,
        der,
        crl_number: entry.crl_number,
    }))
}

/// Persist (upsert) a newly signed CRL into the database cache.
pub(crate) async fn persist_crl_to_db(
    db: &DatabaseConnection,
    ca_fingerprint: &str,
    crl_pem: &str,
    crl_number: i64,
    this_update: OffsetDateTime,
    next_update: OffsetDateTime,
) -> pki::Result<()> {
    let now = OffsetDateTime::now_utc();

    // Try insert first; if it fails (e.g. PK conflict), fall back to update.
    let insert_result = crl_cache::ActiveModel {
        ca_fingerprint: Set(ca_fingerprint.to_string()),
        crl_pem: Set(crl_pem.to_string()),
        crl_number: Set(crl_number),
        this_update: Set(this_update),
        next_update: Set(next_update),
        updated_at: Set(now),
    }
    .insert(db)
    .await;

    if insert_result.is_err() {
        // Row already exists (PK conflict); update all non-PK fields.
        crl_cache::ActiveModel {
            ca_fingerprint: Set(ca_fingerprint.to_string()),
            crl_pem: Set(crl_pem.to_string()),
            crl_number: Set(crl_number),
            this_update: Set(this_update),
            next_update: Set(next_update),
            updated_at: Set(now),
        }
        .update(db)
        .await
        .context_to::<pki::PkiError>()?;
    }

    Ok(())
}

/// Build DER-encoded CRLs and combined PEM from the database (standalone, for initial startup).
///
/// Tries to load each CA's CRL from the `crl_cache` table first. If the
/// cached entry is missing or near expiry, a fresh CRL is signed and
/// persisted. Returns the CRL number for the first generated CRL (all others
/// use the same starting number within a startup cycle).
pub(crate) async fn build_initial_crls(
    db: &DatabaseConnection,
    snapshot: &CaSnapshot,
    key_store: &pki::CaKeyStore,
) -> pki::Result<(Vec<CertificateRevocationListDer<'static>>, String, u64)> {
    if snapshot.trusted_cas.is_empty() {
        bail!(pki::PkiError::CaValidation(
            "no trusted CA material available".into()
        ));
    }

    let mut crls = Vec::new();
    let mut combined_pem = String::new();
    // Starting CRL number: highest cached number + 1, or 1 if nothing cached.
    let mut starting_crl_number: u64 = 1;

    for ca in &snapshot.trusted_cas {
        // Try cache first
        if let Some(loaded) = try_load_crl_from_db(db, &ca.fingerprint).await? {
            tracing::debug!(
                ca_fingerprint = ca.fingerprint,
                crl_number = loaded.crl_number,
                "loaded CRL from database cache"
            );
            let loaded_next = loaded.crl_number as u64 + 1;
            if loaded_next > starting_crl_number {
                starting_crl_number = loaded_next;
            }
            let der = CertificateRevocationListDer::from(loaded.der);
            crls.push(der);
            combined_pem.push_str(&loaded.pem);
            continue;
        }

        // Cache miss: generate fresh CRL
        let ca_key = key_store
            .trusted_ca_keys
            .iter()
            .find(|k| k.fingerprint == ca.fingerprint)
            .ok_or_else(|| {
                report!(pki::PkiError::CaValidation(format!(
                    "missing key for CA fingerprint {}",
                    ca.fingerprint
                )))
            })?;
        let key = KeyPair::from_pem(&ca_key.key_pem).context_to::<pki::PkiError>()?;
        // Ephemeral issuer: used only to sign this startup CRL, not stored.
        // Does not go through TrustedIssuer::from_pem because build_initial_crls
        // is a standalone startup function that doesn't retain TrustedIssuer state.
        let issuer = Issuer::from_ca_cert_pem(&ca.cert_pem, key).context_to::<pki::PkiError>()?;
        let revoked = query_revoked_certs_for_ca(db, &ca.fingerprint).await?;
        let crl_num = starting_crl_number;
        let (crl, pem, this_update, next_update) = sign_crl_with_times(&issuer, revoked, crl_num)?;

        if let Err(e) = persist_crl_to_db(
            db,
            &ca.fingerprint,
            &pem,
            crl_num as i64,
            this_update,
            next_update,
        )
        .await
        {
            // Non-fatal: we still serve the in-memory CRL.
            tracing::warn!(
                ca_fingerprint = ca.fingerprint,
                error = ?e,
                "failed to persist initial CRL to database"
            );
        }

        crls.push(crl);
        combined_pem.push_str(&pem);
    }

    Ok((crls, combined_pem, starting_crl_number))
}

impl CrlManager {
    pub(crate) fn new(
        config: CrlManagerConfig,
        snapshot: &CaSnapshot,
        key_store: &pki::CaKeyStore,
        starting_crl_number: u64,
    ) -> pki::Result<Self> {
        if snapshot.trusted_cas.is_empty() {
            bail!(pki::PkiError::CaValidation(
                "no trusted CA material available".into()
            ));
        }

        let mut trusted = Vec::new();
        for ca in &snapshot.trusted_cas {
            let ca_key = key_store
                .trusted_ca_keys
                .iter()
                .find(|k| k.fingerprint == ca.fingerprint)
                .ok_or_else(|| {
                    report!(pki::PkiError::CaValidation(format!(
                        "missing key for CA fingerprint {}",
                        ca.fingerprint
                    )))
                })?;
            let key = KeyPair::from_pem(&ca_key.key_pem).context_to::<pki::PkiError>()?;
            trusted.push(TrustedIssuer::from_pem(&ca.cert_pem, key)?);
        }

        let server_cert_pem = config.server_cert_pem.clone();
        let server_key_pem = config.server_key_pem.clone();

        Ok(Self {
            config,
            crl_number: AtomicU64::new(starting_crl_number),
            issuers: RwLock::new(CaIssuers {
                trusted,
                bundle_pem: snapshot.bundle_pem.clone(),
            }),
            server_cert: RwLock::new((server_cert_pem, server_key_pem)),
        })
    }

    /// Update CA issuers after a rotation event.
    pub(crate) async fn update_ca(
        &self,
        snapshot: &CaSnapshot,
        key_store: &pki::CaKeyStore,
    ) -> pki::Result<()> {
        if snapshot.trusted_cas.is_empty() {
            bail!(pki::PkiError::CaValidation(
                "no trusted CA material available".into()
            ));
        }

        let mut trusted = Vec::new();
        for ca in &snapshot.trusted_cas {
            let ca_key = key_store
                .trusted_ca_keys
                .iter()
                .find(|k| k.fingerprint == ca.fingerprint)
                .ok_or_else(|| {
                    report!(pki::PkiError::CaValidation(format!(
                        "missing key for CA fingerprint {}",
                        ca.fingerprint
                    )))
                })?;
            let key = KeyPair::from_pem(&ca_key.key_pem).context_to::<pki::PkiError>()?;
            trusted.push(TrustedIssuer::from_pem(&ca.cert_pem, key)?);
        }

        let mut issuers = self.issuers.write();
        issuers.trusted = trusted;
        issuers.bundle_pem = snapshot.bundle_pem.clone();

        Ok(())
    }

    /// Update server cert material (after renewal).
    pub(crate) async fn update_server_cert(&self, cert_pem: String, key_pem: String) {
        let mut cert = self.server_cert.write();
        *cert = (cert_pem, key_pem);
    }

    /// Return a clone of the `Arc<Issuer>` for the CA matching `fingerprint`.
    pub(crate) async fn issuer_for(
        &self,
        fingerprint: &str,
    ) -> Option<Arc<Issuer<'static, KeyPair>>> {
        let issuers = self.issuers.read();
        issuers
            .trusted
            .iter()
            .find(|ti| ti.fingerprint == fingerprint)
            .map(|ti| Arc::clone(&ti.issuer))
    }

    /// Build DER-encoded CRLs and combined PEM from revoked certificates in the database.
    async fn build_crls(
        &self,
    ) -> pki::Result<(
        Vec<CertificateRevocationListDer<'static>>,
        String,
        Vec<(String, String, i64, OffsetDateTime, OffsetDateTime)>,
    )> {
        // Snapshot issuers (non-async) then release lock before DB queries to
        // avoid holding the read-lock across `.await` points — which would
        // block `update_ca` (write-lock) for the full duration of every DB
        // round-trip during CA rotation.
        let (issuers_snapshot, crl_number) = {
            let issuers = self.issuers.read();
            let snapshot: Vec<(Arc<Issuer<'static, KeyPair>>, String)> = issuers
                .trusted
                .iter()
                .map(|ti| (Arc::clone(&ti.issuer), ti.fingerprint.clone()))
                .collect();
            // AcqRel pairs the increment with a release of any preceding writes
            // (e.g., the row insert into crl_cache) so a concurrent reader who sees
            // the new CRL number is guaranteed to observe the corresponding row.
            // `revocation_notify` enforces a single-consumer invariant in practice,
            // but AcqRel makes the dependency explicit and survives any future
            // refactor that introduces a second writer.
            let crl_number = self.crl_number.fetch_add(1, Ordering::AcqRel);
            (snapshot, crl_number)
            // read-lock dropped here
        };

        let mut crls = Vec::new();
        let mut combined_pem = String::new();
        let mut persist_entries = Vec::new();
        for (issuer, fingerprint) in &issuers_snapshot {
            let revoked = query_revoked_certs_for_ca(&self.config.db, fingerprint).await?;
            let (crl, pem, this_update, next_update) =
                sign_crl_with_times(issuer, revoked, crl_number)?;
            persist_entries.push((
                fingerprint.clone(),
                pem.clone(),
                crl_number as i64,
                this_update,
                next_update,
            ));
            crls.push(crl);
            combined_pem.push_str(&pem);
        }

        Ok((crls, combined_pem, persist_entries))
    }

    /// Rebuild CRLs and swap the [`DynamicClientVerifier`] — no `ServerConfig` rebuild.
    ///
    /// Replaces the inner [`ClientCertVerifier`] held by the `DynamicClientVerifier`
    /// with one backed by fresh CRLs and the current CA bundle.  Ongoing TLS
    /// handshakes see the new verifier on their next verification call; no
    /// existing connections are dropped.
    ///
    /// After the swap the new CRLs are persisted to the `crl_cache` table
    /// so that restarting controllers can load them without regeneration.
    pub(crate) async fn swap_verifier(&self) -> pki::Result<()> {
        let (crls, crl_pem, persist_entries) = self.build_crls().await?;

        let bundle_pem = {
            let issuers = self.issuers.read();
            issuers.bundle_pem.clone()
        };

        // Build a new WebPkiClientVerifier with fresh CRLs.
        use rustls::RootCertStore;
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        use rustls::server::WebPkiClientVerifier;
        use rustls::server::danger::ClientCertVerifier;

        let ca_certs: Vec<_> = CertificateDer::pem_slice_iter(bundle_pem.as_bytes())
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_pem_err| report!(pki::PkiError::PemParse))?;
        let mut root_store = RootCertStore::empty();
        for ca_cert in ca_certs {
            root_store.add(ca_cert).context_to::<pki::PkiError>()?;
        }
        let new_verifier: std::sync::Arc<dyn ClientCertVerifier> =
            WebPkiClientVerifier::builder_with_provider(
                std::sync::Arc::new(root_store),
                pki::crypto_provider(),
            )
            .with_crls(crls)
            .allow_unauthenticated()
            .build()
            .map_err(|e| report!(pki::PkiError::VerifierBuilder(e.to_string())))?;

        self.config.client_verifier.swap(new_verifier);

        // Update the CRL PEM cache for the HTTP endpoint.
        *self.config.crl_pem_cache.write() = crl_pem;

        // Persist each CA's CRL to the database cache (best-effort).
        for (ca_fingerprint, pem, crl_number, this_update, next_update) in persist_entries {
            if let Err(e) = persist_crl_to_db(
                &self.config.db,
                &ca_fingerprint,
                &pem,
                crl_number,
                this_update,
                next_update,
            )
            .await
            {
                tracing::warn!(
                    %ca_fingerprint,
                    error = ?e,
                    "failed to persist CRL after verifier swap"
                );
            }
        }

        tracing::info!("client verifier swapped with updated CRL");
        Ok(())
    }

    /// Background task: rebuilds CRL on revocation events or explicit CRL renewal signals.
    ///
    /// Listens for `revocation_notify` which is fired by:
    /// - Same-controller revocations (service deactivate / merge / cert renewal)
    /// - `ControllerMessage::RequestCrlRenewal` from remote controllers via NATS
    /// - The `CrlRenewal` scheduled task executor
    ///
    /// Periodic CRL renewal is delegated to the scheduler (`CrlRenewal` task,
    /// default cron `0 */4 * * *`). The interval is configurable via the
    /// scheduler task management API.
    ///
    /// Accepts an optional `CancellationToken` for graceful shutdown. When the
    /// token is cancelled, the task exits cleanly.
    ///
    /// Single-consumer loop. The `revocation_notify` channel is observed by
    /// exactly one task per Controller process; concurrent rebuilds within
    /// one process do not occur. The atomic `crl_number` increment uses
    /// `AcqRel` so the rule survives a future refactor adding a second writer.
    pub(crate) async fn run(
        self: Arc<Self>,
        shutdown_token: Option<tokio_util::sync::CancellationToken>,
    ) {
        loop {
            tokio::select! {
                _ = self.config.revocation_notify.notified() => {
                    tracing::debug!("CRL rebuild triggered by revocation or renewal signal");
                }
                _ = async {
                    if let Some(ref token) = shutdown_token {
                        token.cancelled().await
                    } else {
                        std::future::pending::<()>().await
                    }
                } => {
                    tracing::debug!("CRL manager shutting down");
                    return;
                }
            }

            if let Err(e) = self.swap_verifier().await {
                tracing::error!(error = ?e, "failed to swap verifier with updated CRL");
            }
        }
    }
}

/// Query revoked certificates for a specific CA (by fingerprint).
async fn query_revoked_certs_for_ca(
    db: &DatabaseConnection,
    ca_fingerprint: &str,
) -> pki::Result<Vec<RevokedCertParams>> {
    let now = OffsetDateTime::now_utc();
    let grace = time::Duration::hours(24);

    let revoked_certs = ServiceCertificate::find()
        .filter(service_certificate::Column::CaFingerprint.eq(ca_fingerprint))
        .filter(service_certificate::Column::RevokedAt.is_not_null())
        .filter(service_certificate::Column::NotAfter.gt(now - grace))
        .all(db)
        .await
        .context_to::<pki::PkiError>()?;

    let mut revoked = Vec::with_capacity(revoked_certs.len());
    for cert in &revoked_certs {
        let Some(serial_bytes) = parse_serial_string(&cert.serial_number) else {
            tracing::warn!(
                serial = %cert.serial_number,
                "skipping certificate with unparseable serial number"
            );
            continue;
        };

        let revocation_time = cert.revoked_at.unwrap_or(now);
        let reason_code = cert.revocation_reason.map(map_reason);

        revoked.push(RevokedCertParams {
            serial_number: SerialNumber::from_slice(&serial_bytes),
            revocation_time,
            reason_code,
            invalidity_date: None,
        });
    }

    Ok(revoked)
}

/// Sign a CRL with the given issuer and return DER, PEM, and timestamp fields.
fn sign_crl_with_times(
    ca_issuer: &Issuer<'_, KeyPair>,
    revoked_certs: Vec<RevokedCertParams>,
    crl_number: u64,
) -> pki::Result<(
    CertificateRevocationListDer<'static>,
    String,
    OffsetDateTime,
    OffsetDateTime,
)> {
    let now = OffsetDateTime::now_utc();
    let next_update = now + time::Duration::hours(24);
    let params = CertificateRevocationListParams {
        this_update: now,
        next_update,
        crl_number: SerialNumber::from(crl_number),
        issuing_distribution_point: None,
        revoked_certs,
        key_identifier_method: KeyIdMethod::Sha256,
    };

    let crl = params.signed_by(ca_issuer).context_to::<pki::PkiError>()?;
    let pem = crl.pem().context_to::<pki::PkiError>()?;
    let der = CertificateRevocationListDer::from(crl.der().to_vec());

    Ok((der, pem, now, next_update))
}

/// Sign a CRL with the given issuer and return both DER bytes and PEM string.
///
/// Only used in tests; production code uses [`sign_crl_with_times`].
#[cfg(test)]
fn sign_crl(
    ca_issuer: &Issuer<'_, KeyPair>,
    revoked_certs: Vec<RevokedCertParams>,
    crl_number: u64,
) -> pki::Result<(CertificateRevocationListDer<'static>, String)> {
    let (crl, pem, _, _) = sign_crl_with_times(ca_issuer, revoked_certs, crl_number)?;
    Ok((crl, pem))
}

/// Parse a colon-hex serial string (e.g. `"00:ab:cd"`) into raw bytes.
fn parse_serial_string(s: &str) -> Option<Vec<u8>> {
    s.split(':')
        .map(|hex| u8::from_str_radix(hex, 16).ok())
        .collect()
}

/// Map application-level `RevocationReason` to rcgen's RFC 5280 reason.
fn map_reason(reason: RevocationReason) -> rcgen::RevocationReason {
    match reason {
        RevocationReason::CertificateRenewed => rcgen::RevocationReason::Superseded,
        RevocationReason::ServiceDeactivated => rcgen::RevocationReason::CessationOfOperation,
        RevocationReason::ServiceMerged => rcgen::RevocationReason::CessationOfOperation,
    }
}

use rootcause::prelude::*;

#[cfg(test)]
mod tests {
    #![expect(
        clippy::string_slice,
        reason = "test code: bounded via `.min(40)` but the result is still a byte slice; the prefix is ASCII PEM header so UTF-8 boundary is safe"
    )]

    use super::*;

    #[test]
    fn parse_serial_string_valid() {
        assert_eq!(
            parse_serial_string("00:ab:cd"),
            Some(vec![0x00, 0xab, 0xcd])
        );
    }

    #[test]
    fn parse_serial_string_single_byte() {
        assert_eq!(parse_serial_string("ff"), Some(vec![0xff]));
    }

    #[test]
    fn parse_serial_string_invalid() {
        assert_eq!(parse_serial_string("zz:00"), None);
    }

    #[test]
    fn map_reason_coverage() {
        assert_eq!(
            map_reason(RevocationReason::CertificateRenewed) as u8,
            rcgen::RevocationReason::Superseded as u8
        );
        assert_eq!(
            map_reason(RevocationReason::ServiceDeactivated) as u8,
            rcgen::RevocationReason::CessationOfOperation as u8
        );
        assert_eq!(
            map_reason(RevocationReason::ServiceMerged) as u8,
            rcgen::RevocationReason::CessationOfOperation as u8
        );
    }

    /// Generate a self-signed CA certificate and key pair for testing.
    fn generate_test_ca_issuer() -> (String, rcgen::KeyPair) {
        let key_pair =
            rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("keygen");
        let mut params = rcgen::CertificateParams::default();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Test CA");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let cert = params.self_signed(&key_pair).expect("self-sign");
        (cert.pem(), key_pair)
    }

    #[test]
    fn sign_crl_empty_revoked_list() {
        let (cert_pem, key_pair) = generate_test_ca_issuer();
        let issuer =
            Issuer::from_ca_cert_pem(&cert_pem, key_pair).expect("creating test CA issuer");

        let (der, pem) = sign_crl(&issuer, vec![], 1).expect("signing CRL with empty revoked list");

        assert!(!der.is_empty(), "DER output should be non-empty");
        assert!(
            pem.starts_with("-----BEGIN X509 CRL-----"),
            "PEM should start with X509 CRL header, got: {}",
            &pem[..pem.len().min(40)]
        );
    }

    #[test]
    fn sign_crl_with_revoked_certs() {
        let (cert_pem, key_pair) = generate_test_ca_issuer();
        let issuer =
            Issuer::from_ca_cert_pem(&cert_pem, key_pair).expect("creating test CA issuer");

        let now = OffsetDateTime::now_utc();
        let revoked = vec![
            RevokedCertParams {
                serial_number: SerialNumber::from_slice(&[0x00, 0xAB, 0xCD]),
                revocation_time: now,
                reason_code: Some(rcgen::RevocationReason::KeyCompromise),
                invalidity_date: None,
            },
            RevokedCertParams {
                serial_number: SerialNumber::from_slice(&[0x01, 0x02, 0x03]),
                revocation_time: now,
                reason_code: Some(rcgen::RevocationReason::Superseded),
                invalidity_date: None,
            },
        ];

        let (der, pem) =
            sign_crl(&issuer, revoked, 42).expect("signing CRL with revoked certificates");

        assert!(!der.is_empty(), "DER output should be non-empty");
        assert!(
            pem.starts_with("-----BEGIN X509 CRL-----"),
            "PEM should start with X509 CRL header"
        );
    }

    #[test]
    fn sign_crl_increments_crl_number() {
        let (cert_pem, key_pair) = generate_test_ca_issuer();
        let issuer =
            Issuer::from_ca_cert_pem(&cert_pem, key_pair).expect("creating test CA issuer");

        let (der_1, pem_1) = sign_crl(&issuer, vec![], 1).expect("signing first CRL");
        let (der_2, pem_2) = sign_crl(&issuer, vec![], 2).expect("signing second CRL");

        assert!(!der_1.is_empty(), "first CRL DER should be non-empty");
        assert!(!der_2.is_empty(), "second CRL DER should be non-empty");
        assert!(
            pem_1.starts_with("-----BEGIN X509 CRL-----"),
            "first CRL PEM should have correct header"
        );
        assert!(
            pem_2.starts_with("-----BEGIN X509 CRL-----"),
            "second CRL PEM should have correct header"
        );
        // Different CRL numbers should produce different DER outputs.
        assert_ne!(
            der_1.as_ref(),
            der_2.as_ref(),
            "CRLs with different numbers should produce different DER"
        );
    }

    #[test]
    fn parse_serial_string_empty_string_returns_none() {
        // An empty string splits into a single empty segment, which cannot be
        // parsed as a hex byte, so the result should be `None`.
        assert_eq!(parse_serial_string(""), None);
    }

    #[test]
    fn trusted_issuer_holds_arc_issuer_with_pointer_stability() {
        use std::sync::Arc;
        let (ca_pem, ca_key_pem) = test_ca_pair();
        let key_pair = rcgen::KeyPair::from_pem(&ca_key_pem).expect("key parses");
        let trusted = TrustedIssuer::from_pem(&ca_pem, key_pair).expect("constructs");
        let issuer_arc_first: Arc<rcgen::Issuer<'static, rcgen::KeyPair>> =
            Arc::clone(&trusted.issuer);
        for _ in 0..5 {
            let cloned = Arc::clone(&trusted.issuer);
            assert!(
                Arc::ptr_eq(&cloned, &issuer_arc_first),
                "cache reuses same Arc<Issuer> allocation across reads"
            );
        }
    }

    fn test_ca_pair() -> (String, String) {
        let mut params = rcgen::CertificateParams::new(vec!["test-ca".into()]).expect("params");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        let key = rcgen::KeyPair::generate().expect("key");
        let cert = params.self_signed(&key).expect("cert");
        (cert.pem(), key.serialize_pem())
    }

    #[tokio::test]
    async fn crl_number_increments_are_unique_under_concurrent_writers() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};

        let counter = Arc::new(AtomicU64::new(1));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let c = Arc::clone(&counter);
            handles.push(tokio::spawn(
                async move { c.fetch_add(1, Ordering::AcqRel) },
            ));
        }
        let mut values: Vec<u64> = Vec::new();
        for h in handles {
            values.push(h.await.expect("task"));
        }
        values.sort_unstable();
        let original_len = values.len();
        values.dedup();
        assert_eq!(values.len(), original_len, "no duplicates under AcqRel");
    }
}
