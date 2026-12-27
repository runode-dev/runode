//! 本地域名的证书：这台电脑自己的根证书，和用它现签的各个域名的证书。根证书只管得了 `DOMAIN` 下的域名。

use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer,
    KeyPair, KeyUsagePurpose, NameConstraints, PKCS_ECDSA_P256_SHA256,
};
use runode_types::engine::DOMAIN;
use rustls::{
    ServerConfig,
    crypto::ring,
    pki_types::PrivateKeyDer,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};

use super::{is_local, normal};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// 根证书管多少天。
const ROOT_DAYS: u32 = 3650;

/// 一个域名的证书管多少天。苹果的系统不认超过 825 天的。
const LEAF_DAYS: u32 = 800;

/// 根证书的 DER，还没有时先生成。
pub fn root_certificate(root: &Path) -> io::Result<Vec<u8>> {
    Ok(load(root)?.0)
}

/// 收 HTTPS 连接用的配置：按对方要的域名现签证书，`DOMAIN` 以外的不签。
// rustls 弃用 ring 是因为它不支持抗量子算法，本机的连接用不着。
#[allow(deprecated)]
pub fn server_config(root: &Path) -> io::Result<Arc<ServerConfig>> {
    let (_, key) = load(root)?;
    let signer = Signer { issuer: Issuer::new(root_params(), key), signed: Mutex::default() };
    let mut config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(signer));
    // 解出来的原样转给容器的 HTTP 端口，那边不一定会说 HTTP/2。
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// 根证书的 DER 和它的私钥；还没有、读不出来，或者剩下的日子不够再签一张证书时，重新生成一份。
fn load(root: &Path) -> io::Result<(Vec<u8>, KeyPair)> {
    let dir = root.join("domains");
    runode_paths::create_private(&dir)?;
    // 几个进程同时来时，后来的等先来的写好。
    let lock = runode_paths::private_options().write(true).create(true).truncate(false).open(dir.join("lock"))?;
    lock.lock()?;
    let (certificate_path, key_path) = (dir.join("root.der"), dir.join("root.key"));
    if let Some(stored) = stored(&certificate_path, &key_path) {
        return Ok(stored);
    }
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(io::Error::other)?;
    let certificate = root_params().self_signed(&key).map_err(io::Error::other)?.der().to_vec();
    // 证书最后写：写到一半断了时没有证书，下次重新生成，不会留下对不上的一对。
    match fs::remove_file(&certificate_path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    runode_paths::replace_private(&key_path, key.serialized_der())?;
    runode_paths::replace_private(&certificate_path, &certificate)?;
    Ok((certificate, key))
}

fn stored(certificate: &Path, key: &Path) -> Option<(Vec<u8>, KeyPair)> {
    // 文件是生成的时候写的，之后不改。
    let age = fs::metadata(certificate).ok()?.modified().ok()?.elapsed().unwrap_or_default();
    if age > DAY * (ROOT_DAYS - LEAF_DAYS) {
        return None;
    }
    Some((fs::read(certificate).ok()?, KeyPair::try_from(fs::read(key).ok()?).ok()?))
}

/// 从现在起管 `days` 天的证书，主题的名字是 `name`。
fn params(name: &str, days: u32) -> CertificateParams {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    // 早一天生效：钟慢一点的程序也认。
    let from = rcgen::date_time_ymd(1970, 1, 1) + now - DAY;
    let mut params = CertificateParams::default();
    (params.not_before, params.not_after) = (from, from + DAY * days);
    params.distinguished_name.push(DnType::CommonName, name);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params
}

fn root_params() -> CertificateParams {
    let mut params = params(&format!("Runode local domains ({DOMAIN})"), ROOT_DAYS);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![GeneralSubtree::DnsName(DOMAIN.to_owned())],
        // 只写了许可哪些域名时，签给 IP 地址的不受限制。
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::V4([0; 4], [0; 4])),
            GeneralSubtree::IpAddress(CidrSubnet::V6([0; 16], [0; 16])),
        ],
    });
    params
}

/// 按域名现签证书，签过的留着。
#[derive(Debug)]
struct Signer {
    issuer: Issuer<'static, KeyPair>,
    signed: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl Signer {
    fn sign(&self, domain: &str) -> io::Result<CertifiedKey> {
        // 每张证书用自己的私钥：序列号是从公钥算的，同一个签发者的不能重。
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(io::Error::other)?;
        let mut params = params("Runode local domain", LEAF_DAYS);
        params.subject_alt_names = vec![rcgen::SanType::DnsName(domain.try_into().map_err(io::Error::other)?)];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.use_authority_key_identifier_extension = true;
        let certificate = params.signed_by(&key, &self.issuer).map_err(io::Error::other)?;
        let key = PrivateKeyDer::Pkcs8(key.serialize_der().into());
        let key = ring::sign::any_ecdsa_type(&key).map_err(io::Error::other)?;
        Ok(CertifiedKey::new(vec![certificate.into()], key))
    }
}

impl ResolvesServerCert for Signer {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let domain = normal(hello.server_name()?);
        if !is_local(&domain) {
            return None;
        }
        let mut signed = self.signed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = signed.get(&domain) {
            return Some(Arc::clone(known));
        }
        let fresh = self.sign(&domain).inspect_err(|err| tracing::warn!("cannot sign for {domain}: {err}"));
        let fresh = Arc::new(fresh.ok()?);
        signed.insert(domain, Arc::clone(&fresh));
        Some(fresh)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use rustls::{
        CertificateError, Error, RootCertStore,
        client::{WebPkiServerVerifier, danger::ServerCertVerifier},
        pki_types::{CertificateDer, ServerName, UnixTime},
    };

    use super::*;
    use crate::sites::tests::Scratch;

    #[test]
    fn everyone_gets_the_same_root() {
        let scratch = Scratch::new("same-root");
        let roots: Vec<_> = thread_each(8, || root_certificate(&scratch.0).unwrap());
        assert!(roots.windows(2).all(|pair| pair[0] == pair[1]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &str| fs::metadata(scratch.0.join(path)).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode("domains"), mode("domains/root.key")), (0o700, 0o600));
        }
    }

    fn thread_each<T: Send>(count: usize, run: impl Fn() -> T + Sync) -> Vec<T> {
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..count).map(|_| scope.spawn(&run)).collect();
            threads.into_iter().map(|it| it.join().unwrap()).collect()
        })
    }

    #[test]
    fn the_root_is_replaced_when_a_file_is_missing_or_it_gets_old() {
        let scratch = Scratch::new("new-root");
        let file = |name: &str| scratch.0.join("domains").join(name);
        let mut last = root_certificate(&scratch.0).unwrap();
        let mut renewed = |change: &dyn Fn()| {
            change();
            let root = root_certificate(&scratch.0).unwrap();
            std::mem::replace(&mut last, root.clone()) != root
        };
        let aged = |days: u32| {
            let file = File::options().write(true).open(file("root.der")).unwrap();
            file.set_modified(SystemTime::now() - DAY * days).unwrap();
        };
        assert!(!renewed(&|| {}));
        assert!(renewed(&|| fs::remove_file(file("root.key")).unwrap()));
        assert!(renewed(&|| fs::remove_file(file("root.der")).unwrap()));
        assert!(renewed(&|| fs::write(file("root.key"), "broken").unwrap()));
        assert!(!renewed(&|| aged(ROOT_DAYS - LEAF_DAYS - 1)));
        assert!(renewed(&|| aged(ROOT_DAYS - LEAF_DAYS + 1)));
    }

    /// 根证书的私钥泄露了，也冒充不了别的网站。
    #[test]
    fn only_local_domains_pass() {
        let scratch = Scratch::new("constraints");
        let (root, key) = load(&scratch.0).unwrap();
        let signer = Signer { issuer: Issuer::new(root_params(), key), signed: Mutex::default() };
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(root)).unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider).build().unwrap();
        let check = |domain: &str| {
            let leaf = signer.sign(domain).unwrap();
            let name = ServerName::try_from(domain.to_owned()).unwrap();
            verifier.verify_server_cert(&leaf.cert[0], &[], &name, &[], UnixTime::now()).map(drop)
        };
        for name in ["web", "web.shop", "a-b.c.d"] {
            assert_eq!(check(&format!("{name}.{DOMAIN}")), Ok(()), "{name}");
        }
        for domain in ["example.com", "web.local", &format!("not{DOMAIN}")] {
            let refused = check(domain).unwrap_err();
            assert!(matches!(refused, Error::InvalidCertificate(CertificateError::Other(_))), "{domain}: {refused:?}");
        }
    }
}
