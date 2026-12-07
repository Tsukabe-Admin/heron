//! Heron's own certificate authority, with which the site filter reads a sandbox's HTTPS.
//!
//! A "sites" sandbox made to trust it is served, for each site it opens a TLS connection to, a
//! certificate the filter makes there and then for that one name and signs with the authority's
//! key: the filter then sees each request inside, and passes on only one for the site the
//! connection was opened for. Only the filter makes the authority, when it starts and finds
//! none, and keeps it in Heron's state folder, in a folder only the user may enter, its key in a
//! file only they may read. A new sandbox is given the certificate the running filter answers
//! with on its socket: the very one it signs with, whatever has become of the file since. It is
//! put into sandboxes only, never into this PC's own list of authorities: a key that signs for
//! any site must not be one this PC's programs believe. With its file removed, a new one is made
//! at the filter's next start; sandboxes made before then trust the old one, and their HTTPS
//! fails until they are made again.

use std::{
    collections::{HashMap, VecDeque},
    fs::{self, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, ensure};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SerialNumber,
};
use rustls::{
    ServerConfig,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject},
    server::ServerSessionMemoryCache,
};

/// What a person reading a list of certificates sees it called.
const NAME: &str = "Heron site filter (this PC only)";
/// The folder in Heron's state folder, and the file in it that holds the key and the
/// certificate, in PEM.
const FOLDER: &str = "site-filter";
const FILE: &str = "authority.pem";
const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const END: &str = "-----END CERTIFICATE-----";
/// How long the authority is good for: it is made again only when its file is gone.
const AUTHORITY_LIFE: Duration = Duration::from_secs(20 * 365 * 24 * 3600);
/// How long a site's certificate is good for, and how long one is served before a new one is
/// made: a sandbox lives four hours at most, and one that kept a certificate keeps it briefly.
const SITE_LIFE: Duration = Duration::from_secs(3 * 24 * 3600);
const SITE_RENEW: Duration = Duration::from_secs(24 * 3600);
/// How far a guest's clock may be behind this PC's.
const SKEW: Duration = Duration::from_secs(3600);
/// The most sites whose certificates are kept at once, and the TLS sessions kept for each, so
/// that a client may resume one rather than make a whole new handshake.
const MOST_SITES: usize = 256;
const SESSIONS_PER_SITE: usize = 32;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Heron's certificate authority, ready to sign a certificate for a site.
pub struct Authority {
    issuer: Issuer<'static, KeyPair>,
    /// Its certificate in PEM, as a guest's list of authorities takes it.
    certificate: String,
}

impl Authority {
    /// Heron's authority, in `~/.local/state/heron/site-filter`, made there when there is none.
    /// The site filter's alone to call: anyone else takes the certificate from the running filter.
    pub fn of_user() -> Result<Self> {
        Self::at(&heron_core::state_dir()?.join(FOLDER))
    }

    /// The authority kept in the folder `dir`, made there when it holds none. A link at the
    /// folder or at its file is not followed: Heron's key is never written, or read, elsewhere.
    pub fn at(dir: &Path) -> Result<Self> {
        own_folder(dir)?;
        let path = dir.join(FILE);
        let text = match read_own(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (made, text) = Self::make()?;
                match write_new(dir, &path, &text) {
                    Ok(()) => return Ok(made),
                    // Another filter, starting at the same moment, made it first: theirs is the one.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        read_own(&path).with_context(|| format!("could not read {}", path.display()))?
                    }
                    Err(error) => return Err(error).with_context(|| format!("could not write {}", path.display())),
                }
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "could not read {}; Heron does not follow a link there: remove it, and a new authority is made",
                        path.display()
                    )
                });
            }
        };
        Self::from_pem(&text).with_context(|| {
            format!(
                "{} does not hold Heron's certificate authority: remove it, and a new one is made",
                path.display()
            )
        })
    }

    /// A new authority, and the text of its file: the key, then the certificate.
    fn make() -> Result<(Self, String)> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = authority_params();
        let now = SystemTime::now();
        params.not_before = (now - SKEW).into();
        params.not_after = (now + AUTHORITY_LIFE).into();
        params.serial_number = Some(serial()?);
        let certificate = params.self_signed(&key)?.pem();
        let text = format!("{}{certificate}", key.serialize_pem());
        let issuer = Issuer::new(params, key);
        Ok((Self { issuer, certificate }, text))
    }

    /// The authority in `text`, as `make` wrote it.
    fn from_pem(text: &str) -> Result<Self> {
        let key = PrivatePkcs8KeyDer::from_pem_slice(text.as_bytes())?;
        let key = KeyPair::from_pkcs8_der_and_sign_algo(&key, &PKCS_ECDSA_P256_SHA256)?;
        let begin = text.find(BEGIN).context("it holds no certificate")?;
        let end = begin + text[begin..].find(END).context("its certificate does not end")? + END.len();
        let certificate = format!("{}\n", &text[begin..end]);
        CertificateDer::from_pem_slice(certificate.as_bytes())?;
        // What signs needs only the authority's name and key: the same name, made the same way,
        // is the certificate's subject, and the key's own identifier names it in what it signs.
        let issuer = Issuer::new(authority_params(), key);
        Ok(Self { issuer, certificate })
    }

    /// Its certificate in PEM, for a guest to trust.
    pub fn certificate(&self) -> &str {
        &self.certificate
    }

    /// A certificate for `host` alone, signed by the authority, and its key.
    fn sign(&self, host: &str) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = CertificateParams::new(vec![host.to_owned()])?;
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, host);
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let now = SystemTime::now();
        params.not_before = (now - SKEW).into();
        params.not_after = (now + SITE_LIFE).into();
        params.serial_number = Some(serial()?);
        let certificate = params.signed_by(&key, &self.issuer)?;
        let key = PrivatePkcs8KeyDer::from(key.serialize_der());
        Ok((certificate.der().clone(), key.into()))
    }
}

/// What the authority's certificate says of it, but for its dates and serial number: an
/// authority that may sign certificates for sites only, not other authorities (`pathlen 0`).
fn authority_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, NAME);
    params.distinguished_name.push(DnType::OrganizationName, "Heron");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    params
}

/// The cryptography Heron's TLS is done with: *ring*, which rustls marks deprecated since
/// 0.23.48 for want of a post-quantum key exchange. Between a sandbox and the filter that is moot
/// (it never leaves this PC); toward a site the exchange is classical X25519 or P-256. The one
/// provider that has it, aws-lc-rs, builds a large C library into Heron.
#[allow(deprecated)]
pub fn crypto() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A serial number of 127 random bits: no two certificates of the authority share one.
fn serial() -> Result<SerialNumber> {
    let mut bytes = [0; 16];
    crypto()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("could not get random bytes"))?;
    bytes[0] &= 0x7f;
    Ok(SerialNumber::from_slice(&bytes))
}

/// Makes the folder `dir` for the user alone, unless it is there. One that is a link, or no
/// folder, is refused; one that others may enter is closed to them.
fn own_folder(dir: &Path) -> Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("could not create {}", dir.display()));
        }
        _ => {}
    }
    let found = fs::symlink_metadata(dir).with_context(|| format!("could not look at {}", dir.display()))?;
    ensure!(
        found.is_dir(),
        "{} is not a folder (a link, say), and Heron does not follow it: remove it",
        dir.display()
    );
    if found.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))
            .with_context(|| format!("could not close {} to others", dir.display()))?;
    }
    Ok(())
}

/// The text of the file `path`, not through a link, closing it to others if it was open.
fn read_own(path: &Path) -> io::Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let found = file.metadata()?;
    if !found.is_file() {
        return Err(io::Error::other("it is not a file"));
    }
    if found.permissions().mode() & 0o077 != 0 {
        file.set_permissions(Permissions::from_mode(0o600))?;
    }
    let mut text = String::new();
    (&mut file).take(64 * 1024).read_to_string(&mut text)?;
    Ok(text)
}

/// Writes `text` to `path` in the folder `dir`, for the user alone, unless something is there
/// already, a link among them (`AlreadyExists`). It is written beside it first and then linked
/// in place: nobody reads half of it.
fn write_new(dir: &Path, path: &Path, text: &str) -> io::Result<()> {
    let suffix = heron_core::random_hex(12).map_err(io::Error::other)?;
    let beside = dir.join(format!(".{FILE}.{suffix}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&beside)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::hard_link(&beside, path));
    let _ = fs::remove_file(&beside);
    written
}

/// The certificates of the sites sandboxes open, made on demand and kept a while, each as the
/// TLS settings that serve a connection opened for that site.
pub struct Sites {
    authority: Authority,
    provider: Arc<CryptoProvider>,
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    by_site: HashMap<String, (Instant, Arc<ServerConfig>)>,
    /// The oldest first: the first to go when more than `MOST_SITES` are kept.
    order: VecDeque<String>,
}

impl Sites {
    pub fn new(authority: Authority, provider: Arc<CryptoProvider>) -> Self {
        Self {
            authority,
            provider,
            kept: Mutex::new(Kept::default()),
        }
    }

    /// The certificate of the authority these are signed by, in PEM, for a sandbox to trust.
    pub fn certificate(&self) -> &str {
        self.authority.certificate()
    }

    /// What serves a TLS connection opened for `host`: a certificate for that name alone,
    /// offering HTTP/1.1. The filter offers HTTP/2 instead, with the same certificate and
    /// sessions (`proxy::speaking_h2`), when the site takes it, and checks each stream against
    /// the one name the connection was opened for.
    pub fn serve(&self, host: &str) -> Result<Arc<ServerConfig>> {
        if let Some((made, config)) = lock(&self.kept).by_site.get(host)
            && made.elapsed() < SITE_RENEW
        {
            return Ok(config.clone());
        }
        let (certificate, key) = self.authority.sign(host)?;
        let mut config = ServerConfig::builder_with_provider(self.provider.clone())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        // Each site's settings keep their own sessions: one is resumed only in a connection for
        // the site it was made for (rustls also checks the name it was made with).
        config.session_storage = ServerSessionMemoryCache::new(SESSIONS_PER_SITE);
        let config = Arc::new(config);
        let mut kept = lock(&self.kept);
        if kept
            .by_site
            .insert(host.to_owned(), (Instant::now(), config.clone()))
            .is_none()
        {
            kept.order.push_back(host.to_owned());
        }
        while kept.order.len() > MOST_SITES {
            if let Some(oldest) = kept.order.pop_front() {
                kept.by_site.remove(&oldest);
            }
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rustls::{
        RootCertStore,
        client::{WebPkiServerVerifier, danger::ServerCertVerifier},
        pki_types::{ServerName, UnixTime},
    };

    use super::*;

    fn folder() -> PathBuf {
        let dir = heron_core::test_tmp().join(format!("heron-authority-test-{}", heron_core::random_hex(12).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn root_of(authority: &Authority) -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(authority.certificate().as_bytes()).unwrap()
    }

    /// Whether `chain` (the site's certificate first) passes for `host` with `root` as the one
    /// authority trusted, as a guest checks it.
    fn passes(
        root: CertificateDer<'static>,
        chain: &[CertificateDer<'static>],
        host: &str,
    ) -> Result<(), rustls::Error> {
        let mut roots = RootCertStore::empty();
        roots.add(root).unwrap();
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), crypto())
            .build()
            .unwrap();
        let name = ServerName::try_from(host.to_owned()).unwrap();
        verifier
            .verify_server_cert(&chain[0], &chain[1..], &name, &[], UnixTime::now())
            .map(|_| ())
    }

    #[test]
    fn heron_s_authority_is_made_once_kept_for_the_user_alone_and_named_plainly() {
        let base = folder();
        let dir = base.join("site-filter");
        let made = Authority::at(&dir).unwrap();
        let file = dir.join(FILE);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        let again = Authority::at(&dir).unwrap();
        assert_eq!(
            made.certificate(),
            again.certificate(),
            "the next start uses the same one"
        );
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("-----BEGIN PRIVATE KEY-----") && text.ends_with(made.certificate()));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "nothing is left beside it");
        let der = CertificateDer::from_pem_slice(made.certificate().as_bytes()).unwrap();
        assert!(
            der.windows(NAME.len()).any(|window| window == NAME.as_bytes()),
            "a person reading a list of certificates sees what it is"
        );
        // An authority that may sign certificates for sites only, not other authorities: basic
        // constraints (2.5.29.19), critical, `CA:TRUE, pathlen:0`. OpenSSL, which most of a
        // guest's tools use, refuses a chain through an authority it signed; rustls checks no
        // limits of the authority a chain ends in.
        let constraints = [
            0x06, 0x03, 0x55, 0x1d, 0x13, 0x01, 0x01, 0xff, 0x04, 0x08, 0x30, 0x06, 0x01, 0x01, 0xff, 0x02, 0x01, 0x00,
        ];
        assert!(der.windows(constraints.len()).any(|window| window == constraints));
        // Opened to others by hand, it is closed again at the next start.
        fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        assert_eq!(Authority::at(&dir).unwrap().certificate(), made.certificate());
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_link_planted_at_the_authority_or_its_folder_is_not_followed() {
        let base = folder();
        let dir = base.join("site-filter");
        fs::create_dir(&dir).unwrap();
        let elsewhere = base.join("elsewhere.pem");
        std::os::unix::fs::symlink(&elsewhere, dir.join(FILE)).unwrap();
        let refused = Authority::at(&dir).err().unwrap();
        assert!(format!("{refused:#}").contains("does not follow a link"), "{refused:#}");
        assert!(!elsewhere.exists(), "no key was written through the link");
        // One of the user's made elsewhere is not read through it either.
        let (_, text) = Authority::make().unwrap();
        fs::write(&elsewhere, text).unwrap();
        assert!(Authority::at(&dir).is_err());

        let linked = base.join("linked");
        let real = base.join("real");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let refused = Authority::at(&linked).err().unwrap();
        assert!(refused.to_string().contains("is not a folder"), "{refused:#}");
        assert_eq!(
            fs::read_dir(&real).unwrap().count(),
            0,
            "nothing was written through it"
        );
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_site_s_certificate_is_for_its_exact_name() {
        let base = folder();
        let authority = Authority::at(&base.join("site-filter")).unwrap();
        let (certificate, _) = authority.sign("pypi.org").unwrap();
        let chain = [certificate];
        assert_eq!(passes(root_of(&authority), &chain, "pypi.org"), Ok(()));
        for other in ["www.python.org", "files.pypi.org", "pypi.org.evil.test"] {
            assert!(passes(root_of(&authority), &chain, other).is_err(), "{other}");
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_site_s_settings_are_made_once_and_few_are_kept() {
        let base = folder();
        let sites = Sites::new(Authority::at(&base.join("site-filter")).unwrap(), crypto());
        let first = sites.serve("site-0.test").unwrap();
        assert_eq!(first.alpn_protocols, [b"http/1.1".to_vec()], "HTTP/1.1 only");
        assert!(Arc::ptr_eq(&first, &sites.serve("site-0.test").unwrap()), "kept");
        for number in 1..=MOST_SITES {
            sites.serve(&format!("site-{number}.test")).unwrap();
        }
        assert_eq!(lock(&sites.kept).by_site.len(), MOST_SITES);
        assert_eq!(lock(&sites.kept).order.len(), MOST_SITES);
        assert!(
            !Arc::ptr_eq(&first, &sites.serve("site-0.test").unwrap()),
            "the oldest went, and is made again"
        );
        fs::remove_dir_all(&base).unwrap();
    }
}
