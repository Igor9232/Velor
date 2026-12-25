//! Trust and validation settings of digital signatures: how revocation is
//! checked, whether anything may be downloaded, and which trust sources
//! count besides the Windows certificate store (EU trusted lists, the Adobe
//! Approved Trust List, a folder of the user's own root certificates); also
//! the time-stamping authority used when signing.
//!
//! Stored as `key=value` lines in `signing.txt` in the data folder, with the
//! imported files under `trust\` there:
//! - `trust\lotl-signers\*.cer`: the certificates the user pinned for the EU
//!   list of trusted lists (they are published in the Official Journal of
//!   the EU and not built in);
//! - `trust\eu-lists\`: the downloaded lists (`pdfrust_sign::trustlist`
//!   layout). With history off (`--no-history`, "remember recent documents"
//!   off) downloaded lists are kept in memory only;
//! - `trust\aatl.dat`: a copy of the imported Adobe Approved Trust List.
//!
//! Everything is offline by default. Online checks (revocation data while
//! a document's signatures are checked) need "Allow online checks"; "Update
//! lists now" asks first and names the host it contacts.
//!
//! [`policy`] builds the `pdfrust_sign::Policy` of the background check; it
//! is called on that thread (loading the lists verifies their signatures).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use egui::{Align, Button, Id, Layout, Margin, RichText, TextEdit, Vec2};
use pdfrust_sign::policy::{Anchor, Fetch, RevocationMode, TrustSource};
use pdfrust_sign::trustlist::TrustedLists;
use pdfrust_sign::{Policy, TrustStore};

use crate::l10n::{texts, Text};
use crate::theme::{DANGER, TEXT, TEXT_DIM, WARN};

/// The EU list of the trusted lists (LOTL), as the European Commission
/// publishes it.
pub const LOTL_URL: &str = "https://ec.europa.eu/tools/lotl/eu-lotl.xml";

texts! { pub enum T {
    Title = "Signatures and trust", "Potpisi i pouzdanost";
    Open = "Signatures and trust…", "Potpisi i pouzdanost…";
    SectionValidation = "Validation", "Provjera";
    SectionSources = "Trust sources", "Izvori pouzdanosti";
    SectionTsa = "Time-stamping when signing", "Vremenski žig pri potpisivanju";
    Revocation = "Revocation checking", "Provjera opoziva";
    RevOff = "Off", "Isključena";
    RevSoft = "When available", "Kad je dostupno";
    RevHard = "Required", "Obavezna";
    RevHint = "When available: the revocation data in the document (and, if allowed, online) is used; a missing status is reported but does not change the verdict. Required: without a revocation status for every certificate the trust is not established.",
        "Kad je dostupno: koriste se podaci o opozivu iz dokumenta (i, ako je dopušteno, s mreže); nedostatak statusa navodi se, ali ne mijenja ocjenu. Obavezna: bez statusa opoziva za svaki certifikat pouzdanost nije utvrđena.";
    Online = "Allow online checks", "Dopusti provjere na mreži";
    OnlineHint = "When on, checking a document's signatures may contact the servers named in its certificates (OCSP responders, revocation lists, issuers' certificates), and Windows may download missing issuer certificates. When off, only the data in the document and on this computer is used.",
        "Kad je uključeno, provjera potpisa dokumenta može kontaktirati poslužitelje navedene u njegovim certifikatima (OCSP poslužitelje, popise opozvanih certifikata, certifikate izdavatelja), a Windows može preuzeti certifikate izdavatelja koji nedostaju. Kad je isključeno, koriste se samo podaci iz dokumenta i s ovog računala.";
    Minimums = "Minimum strength", "Najmanja jačina";
    // `{0}`: RSA key bits, `{1}`: digest bits.
    MinimumsValue = "RSA keys of {0} bits; digests of {1} bits (SHA-1 is not accepted for time-stamps and revocation data)", "RSA ključevi od {0} bita; sažeci od {1} bita (SHA-1 se ne prihvaća za vremenske žigove ni podatke o opozivu)";
    SystemStore = "Windows certificate store", "Spremište certifikata sustava Windows";
    SystemStoreHint = "Always used: the root certificates Windows trusts.", "Uvijek se koristi: korijenski certifikati kojima Windows vjeruje.";
    EuLists = "EU Trusted Lists", "Pouzdani popisi EU-a";
    EuListsHint = "Qualified trust service providers of the EU member states: confirms what a certificate claims about being qualified (eIDAS).", "Kvalificirani pružatelji usluga povjerenja država članica EU-a: potvrđuju ono što certifikat navodi o svojoj kvalificiranosti (eIDAS).";
    LotlSigners = "List signing certificates", "Certifikati za potpis popisa";
    LotlExplain = "The list of the EU trusted lists is signed. The certificates that sign it are published in the Official Journal of the European Union and are not built into Velor: download them from that publication and import them here. Lists whose signature does not verify with them are not used.",
        "Popis pouzdanih popisa EU-a je potpisan. Certifikati kojima se potpisuje objavljuju se u Službenom listu Europske unije i nisu ugrađeni u Velor: preuzmite ih iz te objave i uvezite ovdje. Popisi čiji se potpis ne može provjeriti tim certifikatima ne koriste se.";
    ImportLotl = "Import LOTL signing certificates…", "Uvezi certifikate za potpis popisa…";
    NoLotlSigners = "No signing certificates imported.", "Nije uvezen nijedan certifikat za potpis.";
    UpdateLists = "Update lists now…", "Ažuriraj popise sada…";
    UpdateNeedsSigners = "Import the list signing certificates first.", "Najprije uvezite certifikate za potpis popisa.";
    // `{0}`: a host name.
    UpdateConfirm = "Velor will download the list of the EU trusted lists from {0}, and then each member state's list from the address that list names. Continue?", "Velor će preuzeti popis pouzdanih popisa EU-a s adrese {0}, a zatim popis svake države članice s adrese navedene u tom popisu. Nastaviti?";
    Download = "Download", "Preuzmi";
    Updating = "Downloading the lists…", "Preuzimanje popisa…";
    // `{0}`: number of lists written.
    Updated = "Downloaded {0} lists.", "Preuzeto popisa: {0}.";
    UpdateFailed = "The lists could not be updated: {0}", "Popise nije moguće ažurirati: {0}";
    Loading = "Reading the lists…", "Čitanje popisa…";
    NoLists = "No lists loaded.", "Nije učitan nijedan popis.";
    // `{0}`: territory, `{1}`: issue date.
    ListLine = "{0}, issued {1}", "{0}, izdan {1}";
    ListVerified = "signature verified", "potpis provjeren";
    ListPinned = "pinned by its hash (signature not verified)", "potvrđen sažetkom (potpis nije provjeren)";
    ListProblems = "Not used:", "Ne koristi se:";
    MemoryOnly = "History is off: downloaded lists are kept until Velor closes.", "Povijest je isključena: preuzeti popisi čuvaju se dok se Velor ne zatvori.";
    Aatl = "Adobe Approved Trust List", "Adobeov popis odobrenih pouzdanih certifikata (AATL)";
    AatlHint = "A certificate bundle (.p7c, .p7b, .pem, .cer) you obtained; only its CA certificates are used.", "Paket certifikata (.p7c, .p7b, .pem, .cer) koji ste nabavili; koriste se samo njegovi CA certifikati.";
    ImportAatl = "Import from file…", "Uvezi iz datoteke…";
    // `{0}`: number of certificates.
    AatlCount = "{0} CA certificates imported.", "Uvezeno CA certifikata: {0}.";
    AatlNone = "Nothing imported.", "Ništa nije uvezeno.";
    AatlEmpty = "The file holds no CA certificates.", "Datoteka ne sadrži CA certifikate.";
    Roots = "Your root certificates", "Vaši korijenski certifikati";
    RootsHint = "A folder of certificates (.cer, .crt, .pem, .der) to trust as roots, e.g. of your organisation.", "Mapa s certifikatima (.cer, .crt, .pem, .der) kojima se vjeruje kao korijenskima, npr. vaše organizacije.";
    ChooseFolder = "Choose folder…", "Odaberi mapu…";
    // `{0}`: folder, `{1}`: number of certificates.
    RootsValue = "{0} ({1} certificates)", "{0} (certifikata: {1})";
    NoFolder = "No folder chosen.", "Mapa nije odabrana.";
    Remove = "Remove", "Ukloni";
    TsaUrl = "Time-stamping authority", "Izdavatelj vremenskog žiga";
    TsaUrlHint = "https://tsa.example.com/", "https://tsa.primjer.hr/";
    TsaUser = "User name", "Korisničko ime";
    TsaUserHint = "if the authority asks for one", "ako ga izdavatelj traži";
    TsaExplain = "Contacted only when you add a time-stamp. A password is asked each time and is not stored.", "Kontaktira se samo kad dodajete vremenski žig. Lozinka se traži svaki put i ne sprema se.";
    TsaBad = "Not an http or https address.", "To nije http ni https adresa.";
    Close = "Close", "Zatvori";
    Cancel = "Cancel", "Odustani";
    ImportFailed = "Could not import {0}: {1}", "Nije moguće uvesti {0}: {1}";
    NoCertificates = "no certificate found", "nije pronađen nijedan certifikat";
    Filter = "Certificates", "Certifikati";
    PickTitle = "Choose certificates", "Odabir certifikata";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

// ------------------------------------------------------------------ config

/// How revocation is checked (`pdfrust_sign::policy::RevocationMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Revocation {
    Off,
    #[default]
    WhenAvailable,
    Required,
}

impl Revocation {
    fn code(self) -> &'static str {
        match self {
            Revocation::Off => "off",
            Revocation::WhenAvailable => "soft",
            Revocation::Required => "hard",
        }
    }

    fn from_code(s: &str) -> Option<Self> {
        Some(match s {
            "off" => Revocation::Off,
            "soft" => Revocation::WhenAvailable,
            "hard" => Revocation::Required,
            _ => return None,
        })
    }

    pub fn mode(self) -> RevocationMode {
        match self {
            Revocation::Off => RevocationMode::Off,
            Revocation::WhenAvailable => RevocationMode::SoftFail,
            Revocation::Required => RevocationMode::HardFail,
        }
    }
}

/// The settings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustConfig {
    pub revocation: Revocation,
    /// Downloads while checking (off by default).
    pub online: bool,
    pub eu_lists: bool,
    pub roots_dir: Option<PathBuf>,
    pub tsa_url: String,
    pub tsa_user: String,
}

impl TrustConfig {
    pub fn format(&self) -> String {
        let yes = |b: bool| if b { "yes" } else { "no" };
        format!(
            "# Velor signature validation (key=value; a line that cannot be read means the default)\n\
             revocation={}\nonline={}\neu_lists={}\nroots_dir={}\ntsa_url={}\ntsa_user={}\n",
            self.revocation.code(),
            yes(self.online),
            yes(self.eu_lists),
            self.roots_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            one_line(&self.tsa_url),
            one_line(&self.tsa_user),
        )
    }

    pub fn parse(text: &str) -> Self {
        let mut c = TrustConfig::default();
        let b = |v: &str, d: bool| match v.to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" | "on" => true,
            "no" | "false" | "0" | "off" => false,
            _ => d,
        };
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "revocation" => c.revocation = Revocation::from_code(&v.to_ascii_lowercase()).unwrap_or(c.revocation),
                "online" => c.online = b(v, c.online),
                "eu_lists" => c.eu_lists = b(v, c.eu_lists),
                "roots_dir" => c.roots_dir = (!v.is_empty()).then(|| PathBuf::from(v)),
                "tsa_url" => c.tsa_url = v.to_owned(),
                "tsa_user" => c.tsa_user = v.to_owned(),
                _ => {}
            }
        }
        c
    }
}

fn one_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// Whether a time-stamping authority address can be used (empty: none set).
pub fn tsa_url_ok(url: &str) -> bool {
    crate::net::parse_url(url.trim()).is_ok_and(|u| u.user.is_none())
}

static CONFIG: Mutex<Option<TrustConfig>> = Mutex::new(None);
/// Bumped for every change that may change a validation.
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// The folder of the imported and downloaded files (`None`: nothing is
/// stored; always in tests).
fn trust_dir() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(crate::previews::data_root()?.join("trust"))
}

fn config_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(crate::previews::data_root()?.join("signing.txt"))
}

/// The current settings.
pub fn config() -> TrustConfig {
    let mut g = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(|| config_file().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| TrustConfig::parse(&t)).unwrap_or_default()).clone()
}

/// Change the settings (saved at once).
pub fn update(f: impl FnOnce(&mut TrustConfig)) {
    let mut c = config();
    let before = c.clone();
    f(&mut c);
    if c == before {
        return;
    }
    *CONFIG.lock().unwrap_or_else(|e| e.into_inner()) = Some(c.clone());
    if let Some(file) = config_file() {
        let r = (|| -> std::io::Result<()> {
            if let Some(d) = file.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = file.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, c.format())?;
            std::fs::rename(&tmp, &file)
        })();
        if let Err(e) = r {
            log::warn!("could not save the signature settings: {e}");
        }
    }
    // The time-stamping settings do not change a validation.
    if (c.revocation, c.online, c.eu_lists, &c.roots_dir) != (before.revocation, before.online, before.eu_lists, &before.roots_dir) {
        changed();
    }
}

/// Something that changes validations changed: documents are checked again.
pub fn changed() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Bumped by every change of what a validation depends on.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

// ------------------------------------------------------------------ sources

/// Anchors and lists, built once per generation (on a background thread).
struct Cache {
    generation: u64,
    anchors: Vec<Anchor>,
    lists: Option<Arc<TrustedLists>>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
/// Lists downloaded while history is off (never written to disk).
static MEMORY_LISTS: Mutex<Option<Arc<TrustedLists>>> = Mutex::new(None);

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn lotl_dir() -> Option<PathBuf> {
    Some(trust_dir()?.join("lotl-signers"))
}

fn lists_dir() -> Option<PathBuf> {
    Some(trust_dir()?.join("eu-lists"))
}

fn aatl_file() -> Option<PathBuf> {
    Some(trust_dir()?.join("aatl.dat"))
}

/// The pinned LOTL signing certificates (DER).
pub fn lotl_signers() -> Vec<Vec<u8>> {
    let Some(dir) = lotl_dir() else { return Vec::new() };
    let mut out = Vec::new();
    for p in files_in(&dir) {
        if let Ok(b) = std::fs::read(&p) {
            for c in pdfrust_sign::trustlist::certificates_from(&b) {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Root certificates of a folder (certificate files only).
pub fn folder_roots(dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for p in files_in(dir) {
        let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if !matches!(ext.as_str(), "cer" | "crt" | "pem" | "der") {
            continue;
        }
        if let Ok(b) = std::fs::read(&p) {
            for c in pdfrust_sign::trustlist::certificates_from(&b) {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn aatl_anchors() -> Vec<Anchor> {
    aatl_file().and_then(|f| std::fs::read(f).ok()).map(|b| pdfrust_sign::trustlist::aatl_anchors(&b)).unwrap_or_default()
}

/// The EU lists in use (loaded from the cache folder, or kept in memory).
fn load_lists() -> Option<Arc<TrustedLists>> {
    if let Some(l) = MEMORY_LISTS.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(l);
    }
    let dir = lists_dir()?;
    if !dir.join("lotl.xml").is_file() {
        return None;
    }
    Some(Arc::new(TrustedLists::load_dir(&dir, &lotl_signers(), now())))
}

/// The anchors and lists of the current settings (built when missing).
fn sources(c: &TrustConfig) -> (Vec<Anchor>, Option<Arc<TrustedLists>>) {
    let gen = generation();
    if let Some(cache) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|x| x.generation == gen) {
        return (cache.anchors.clone(), cache.lists.clone());
    }
    let mut anchors = aatl_anchors();
    if let Some(dir) = &c.roots_dir {
        anchors.extend(folder_roots(dir).into_iter().map(|cert| Anchor { cert, source: TrustSource::OwnRoots }));
    }
    let lists = if c.eu_lists { load_lists() } else { None };
    if let Some(l) = &lists {
        anchors.extend(l.anchors(now()));
    }
    let mut seen: Vec<Vec<u8>> = Vec::new();
    anchors.retain(|a| {
        let new = !seen.contains(&a.cert);
        seen.push(a.cert.clone());
        new
    });
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Cache { generation: gen, anchors: anchors.clone(), lists: lists.clone() });
    (anchors, lists)
}

/// The validation policy of the settings (call it on a background thread).
pub fn policy() -> Policy {
    let c = config();
    policy_for(&c, sources(&c))
}

/// [`policy`] from given settings and sources (pure, for tests).
pub fn policy_for(c: &TrustConfig, (anchors, lists): (Vec<Anchor>, Option<Arc<TrustedLists>>)) -> Policy {
    // PDFRUST_SIGN_ROOTS (tests, automation) replaces the system store.
    let trust = match TrustStore::from_env() {
        TrustStore::System { .. } => TrustStore::System { offline: !c.online },
        other => other,
    };
    let mut p = Policy::new(trust);
    p.revocation = c.revocation.mode();
    p.online = c.online;
    p.fetcher = c.online.then(|| Arc::new(crate::net::WinHttp) as Arc<dyn Fetch>);
    p.anchors = anchors;
    p.eu_trusted_list = if c.eu_lists { lists } else { None };
    p
}

/// What the dialog shows of the lists.
#[derive(Debug, Clone, Default)]
pub struct ListsStatus {
    /// (territory, issued, signature verified).
    pub lists: Vec<(String, Option<i64>, bool)>,
    pub problems: Vec<String>,
}

fn lists_status() -> ListsStatus {
    match load_lists() {
        Some(l) => ListsStatus {
            lists: l.lists.iter().map(|t| (t.territory.clone(), t.issued, t.signature_verified)).collect(),
            problems: l.problems.clone(),
        },
        None => ListsStatus::default(),
    }
}

/// Download the lists (online; the caller asked the user).
fn refresh_lists(fetch: &dyn Fetch) -> Result<usize, String> {
    let signers = lotl_signers();
    if signers.is_empty() {
        return Err(T::UpdateNeedsSigners.get().into());
    }
    let memory = crate::startup::history_off() || lists_dir().is_none();
    let dir = if memory {
        std::env::temp_dir().join(format!("pdfrust-lists-{}-{:x}", std::process::id(), now()))
    } else {
        lists_dir().ok_or("no data folder")?
    };
    let r = TrustedLists::refresh(&dir, LOTL_URL, &signers, fetch);
    if memory {
        let loaded = r.as_ref().ok().map(|_| Arc::new(TrustedLists::load_dir(&dir, &signers, now())));
        let _ = std::fs::remove_dir_all(&dir);
        if let Some(l) = loaded {
            *MEMORY_LISTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(l);
        }
    }
    changed();
    r.map(|v| v.len())
}

/// Copy the certificates of `src` into the LOTL signer folder; their count.
fn import_lotl(src: &Path) -> Result<usize, String> {
    let b = std::fs::read(src).map_err(|e| e.to_string())?;
    let certs = pdfrust_sign::trustlist::certificates_from(&b);
    if certs.is_empty() {
        return Err(T::NoCertificates.get().into());
    }
    let dir = lotl_dir().ok_or("no data folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for c in &certs {
        let h = pdfrust_sign::DigestAlg::Sha256.digest(&[c.as_slice()]);
        let name: String = h.iter().take(8).map(|b| format!("{b:02x}")).collect();
        std::fs::write(dir.join(format!("{name}.cer")), c).map_err(|e| e.to_string())?;
    }
    changed();
    Ok(certs.len())
}

fn import_aatl(src: &Path) -> Result<usize, String> {
    let b = std::fs::read(src).map_err(|e| e.to_string())?;
    let n = pdfrust_sign::trustlist::aatl_anchors(&b).len();
    if n == 0 {
        return Err(T::AatlEmpty.get().into());
    }
    let f = aatl_file().ok_or("no data folder")?;
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&f, &b).map_err(|e| e.to_string())?;
    changed();
    Ok(n)
}

// ------------------------------------------------------------------ dialog

/// What a background job of the dialog sends back.
enum Job {
    /// The lists' status (after loading or an update).
    Status(ListsStatus, Option<Result<usize, String>>),
    /// A file or folder was chosen.
    Picked(Pick, Option<PathBuf>),
    /// Facts about the imported files.
    Facts(Facts),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    Lotl,
    Aatl,
    Roots,
}

#[derive(Debug, Clone, Default)]
struct Facts {
    lotl: Vec<String>,
    aatl: usize,
    roots: usize,
}

/// The dialog's state.
#[derive(Default)]
pub struct TrustDialog {
    open: bool,
    jobs: Vec<Receiver<Job>>,
    status: Option<ListsStatus>,
    facts: Option<Facts>,
    loading: bool,
    updating: bool,
    confirm_update: bool,
    message: Option<(bool, String)>,
    tsa_url: String,
    tsa_user: String,
}

impl TrustDialog {
    pub fn open(&mut self) {
        if self.open {
            return;
        }
        let c = config();
        *self = TrustDialog { open: true, tsa_url: c.tsa_url, tsa_user: c.tsa_user, ..Default::default() };
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn spawn(&mut self, wake: &Arc<dyn Fn() + Send + Sync>, f: impl FnOnce() -> Job + Send + 'static) {
        let (tx, rx) = channel();
        let w = wake.clone();
        if std::thread::Builder::new()
            .name("pdfrust-trust".into())
            .spawn(move || {
                let _ = tx.send(f());
                w();
            })
            .is_ok()
        {
            self.jobs.push(rx);
        }
    }

    fn refresh_facts(&mut self, wake: &Arc<dyn Fn() + Send + Sync>) {
        let roots_dir = config().roots_dir;
        self.spawn(wake, move || {
            Job::Facts(Facts {
                lotl: lotl_signers().iter().map(|c| pdfrust_sign::trustlist::subject_name(c)).collect(),
                aatl: aatl_anchors().len(),
                roots: roots_dir.as_deref().map_or(0, |d| folder_roots(d).len()),
            })
        });
    }

    fn poll(&mut self, wake: &Arc<dyn Fn() + Send + Sync>) {
        let mut done = Vec::new();
        self.jobs.retain(|rx| match rx.try_recv() {
            Ok(j) => {
                done.push(j);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        for j in done {
            match j {
                Job::Status(s, update) => {
                    self.status = Some(s);
                    self.loading = false;
                    if let Some(r) = update {
                        self.updating = false;
                        self.message = Some(match r {
                            Ok(n) => (false, T::Updated.fill(&[&n])),
                            Err(e) => (true, T::UpdateFailed.fill(&[&e])),
                        });
                        wake();
                    }
                }
                Job::Facts(f) => self.facts = Some(f),
                Job::Picked(_, None) => {}
                Job::Picked(Pick::Roots, Some(dir)) => {
                    update(|c| c.roots_dir = Some(dir));
                    self.refresh_facts(wake);
                    wake();
                }
                Job::Picked(which, Some(file)) => {
                    let r = if which == Pick::Lotl { import_lotl(&file) } else { import_aatl(&file) };
                    if let Err(e) = r {
                        let name = file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned());
                        self.message = Some((true, T::ImportFailed.fill(&[&name, &e])));
                    }
                    self.refresh_facts(wake);
                    if which == Pick::Lotl {
                        self.loading = true;
                        self.spawn(wake, || Job::Status(lists_status(), None));
                    }
                    wake();
                }
            }
        }
    }

    fn pick(&mut self, wake: &Arc<dyn Fn() + Send + Sync>, which: Pick) {
        self.spawn(wake, move || {
            let d = rfd::FileDialog::new().set_title(T::PickTitle.get());
            let p = match which {
                Pick::Roots => d.set_title(T::Roots.get()).pick_folder(),
                Pick::Lotl => d.add_filter(T::Filter.get(), &["cer", "crt", "pem", "der"]).pick_file(),
                Pick::Aatl => d.set_title(T::Aatl.get()).add_filter(T::Filter.get(), &["p7c", "p7b", "pem", "cer", "crt", "der"]).pick_file(),
            };
            Job::Picked(which, p)
        });
    }

    pub fn show(&mut self, ctx: &egui::Context, wake: &Arc<dyn Fn() + Send + Sync>) {
        if !self.open {
            return;
        }
        self.poll(wake);
        if self.facts.is_none() && self.jobs.is_empty() {
            self.facts = Some(Facts::default());
            self.refresh_facts(wake);
            self.loading = true;
            self.spawn(wake, || Job::Status(lists_status(), None));
        }
        let c = config();
        let max_h = (ctx.content_rect().height() - 200.0).max(200.0);
        let width = crate::toolkit::dialog_width(ctx, 560.0);
        let mut close = false;
        let r = egui::Modal::new(Id::unique("pdfrust-trust-settings")).frame(crate::toolkit::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 6.0;
            crate::toolkit::heading(ui, T::Title.get(), "");
            if self.confirm_update {
                self.confirm_panel(ui, wake);
                return;
            }
            crate::toolkit::scroll(ui, "pdfrust-trust-settings-body", max_h, |ui| self.body(ui, &c, wake));
            crate::toolkit::button_row(ui, |ui| {
                if ui.button(T::Close.get()).clicked() {
                    close = true;
                }
            });
        });
        if r.should_close() {
            if self.confirm_update {
                self.confirm_update = false;
            } else {
                close = true;
            }
        }
        if close {
            self.store_tsa();
            self.open = false;
        }
    }

    fn store_tsa(&mut self) {
        let (url, user) = (self.tsa_url.trim().to_owned(), self.tsa_user.trim().to_owned());
        if url.is_empty() || tsa_url_ok(&url) {
            update(|c| {
                c.tsa_url = url;
                c.tsa_user = user;
            });
        }
    }

    fn confirm_panel(&mut self, ui: &mut egui::Ui, wake: &Arc<dyn Fn() + Send + Sync>) {
        let host = crate::net::host_of(LOTL_URL).unwrap_or_default();
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new(T::UpdateConfirm.fill(&[&host])).color(TEXT)).wrap());
        ui.add_space(14.0);
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
            if crate::toolkit::primary(ui, T::Download.get()).clicked() {
                self.confirm_update = false;
                self.updating = true;
                self.message = None;
                self.spawn(wake, || {
                    let r = refresh_lists(&crate::net::WinHttp);
                    Job::Status(lists_status(), Some(r))
                });
            }
            if ui.button(T::Cancel.get()).clicked() {
                self.confirm_update = false;
            }
        });
    }

    fn body(&mut self, ui: &mut egui::Ui, c: &TrustConfig, wake: &Arc<dyn Fn() + Send + Sync>) {
        section(ui, T::SectionValidation.get());
        ui.horizontal(|ui| {
            label(ui, T::Revocation.get());
            ui.add_space(8.0);
            for (v, t) in [(Revocation::Off, T::RevOff), (Revocation::WhenAvailable, T::RevSoft), (Revocation::Required, T::RevHard)] {
                if ui.add(Button::selectable(c.revocation == v, t.get()).min_size(Vec2::new(0.0, 26.0))).clicked() && c.revocation != v {
                    update(|c| c.revocation = v);
                    wake();
                }
            }
        });
        hint(ui, T::RevHint.get());
        let mut online = c.online;
        if ui.checkbox(&mut online, T::Online.get()).changed() {
            update(|c| c.online = online);
            wake();
        }
        hint(ui, T::OnlineHint.get());
        let p = Policy::new(TrustStore::None);
        ui.horizontal_wrapped(|ui| {
            label(ui, T::Minimums.get());
            ui.add(egui::Label::new(RichText::new(T::MinimumsValue.fill(&[&p.min_rsa_bits, &p.min_digest_bits])).color(TEXT_DIM)).wrap());
        });

        section(ui, T::SectionSources.get());
        let mut always = true;
        ui.add_enabled(false, egui::Checkbox::new(&mut always, T::SystemStore.get()));
        hint(ui, T::SystemStoreHint.get());

        ui.add_space(4.0);
        let mut eu = c.eu_lists;
        if ui.checkbox(&mut eu, T::EuLists.get()).changed() {
            update(|c| c.eu_lists = eu);
            wake();
        }
        hint(ui, T::EuListsHint.get());
        if c.eu_lists {
            ui.indent("eu-lists", |ui| self.eu_lists(ui, wake));
        }

        ui.add_space(4.0);
        label(ui, T::Aatl.get());
        hint(ui, T::AatlHint.get());
        let aatl = self.facts.as_ref().map_or(0, |f| f.aatl);
        ui.horizontal(|ui| {
            if ui.button(T::ImportAatl.get()).clicked() {
                self.pick(wake, Pick::Aatl);
            }
            if aatl > 0 {
                ui.label(RichText::new(T::AatlCount.fill(&[&aatl])).color(TEXT_DIM));
                if ui.small_button(T::Remove.get()).clicked() {
                    if let Some(f) = aatl_file() {
                        let _ = std::fs::remove_file(f);
                    }
                    changed();
                    self.refresh_facts(wake);
                    wake();
                }
            } else {
                ui.label(RichText::new(T::AatlNone.get()).color(TEXT_DIM));
            }
        });

        ui.add_space(4.0);
        label(ui, T::Roots.get());
        hint(ui, T::RootsHint.get());
        ui.horizontal(|ui| {
            if ui.button(T::ChooseFolder.get()).clicked() {
                self.pick(wake, Pick::Roots);
            }
            match &c.roots_dir {
                Some(d) => {
                    let n = self.facts.as_ref().map_or(0, |f| f.roots);
                    ui.add(egui::Label::new(RichText::new(T::RootsValue.fill(&[&d.display(), &n])).color(TEXT_DIM)).truncate());
                    if ui.small_button(T::Remove.get()).clicked() {
                        update(|c| c.roots_dir = None);
                        self.refresh_facts(wake);
                        wake();
                    }
                }
                None => {
                    ui.label(RichText::new(T::NoFolder.get()).color(TEXT_DIM));
                }
            }
        });

        section(ui, T::SectionTsa.get());
        egui::Grid::new("tsa-grid").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
            label(ui, T::TsaUrl.get());
            ui.add(TextEdit::singleline(&mut self.tsa_url).margin(Margin::symmetric(8, 5)).hint_text(T::TsaUrlHint.get()).desired_width((ui.available_width() - 8.0).clamp(160.0, 340.0)));
            ui.end_row();
            label(ui, T::TsaUser.get());
            ui.add(TextEdit::singleline(&mut self.tsa_user).margin(Margin::symmetric(8, 5)).hint_text(T::TsaUserHint.get()).desired_width(200.0));
            ui.end_row();
        });
        if !self.tsa_url.trim().is_empty() && !tsa_url_ok(&self.tsa_url) {
            ui.label(RichText::new(T::TsaBad.get()).color(*DANGER).size(crate::theme::CAPTION));
        }
        hint(ui, T::TsaExplain.get());
        if let Some((bad, m)) = &self.message {
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(m).color(if *bad { *DANGER } else { *TEXT_DIM })).wrap());
        }
    }

    fn eu_lists(&mut self, ui: &mut egui::Ui, wake: &Arc<dyn Fn() + Send + Sync>) {
        label(ui, T::LotlSigners.get());
        hint(ui, T::LotlExplain.get());
        let signers = self.facts.as_ref().map(|f| f.lotl.clone()).unwrap_or_default();
        if signers.is_empty() {
            ui.label(RichText::new(T::NoLotlSigners.get()).color(*WARN).size(crate::theme::CAPTION));
        }
        for s in &signers {
            ui.label(RichText::new(format!("• {s}")).color(TEXT_DIM).size(crate::theme::CAPTION));
        }
        ui.horizontal(|ui| {
            if ui.button(T::ImportLotl.get()).clicked() {
                self.pick(wake, Pick::Lotl);
            }
            if !signers.is_empty() && ui.small_button(T::Remove.get()).clicked() {
                if let Some(d) = lotl_dir() {
                    let _ = std::fs::remove_dir_all(d);
                }
                changed();
                self.refresh_facts(wake);
                self.spawn(wake, || Job::Status(lists_status(), None));
                wake();
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let can = !signers.is_empty() && !self.updating;
            let host = crate::net::host_of(LOTL_URL).unwrap_or_default();
            let b = ui.add_enabled(can, Button::new(T::UpdateLists.get())).on_hover_text(LOTL_URL);
            if b.clicked() {
                self.confirm_update = true;
            }
            if signers.is_empty() {
                ui.label(RichText::new(T::UpdateNeedsSigners.get()).color(TEXT_DIM).size(crate::theme::CAPTION));
            } else if self.updating {
                ui.spinner();
                ui.label(RichText::new(T::Updating.get()).color(TEXT_DIM).size(crate::theme::CAPTION));
            } else {
                ui.label(RichText::new(host).color(TEXT_DIM).size(crate::theme::CAPTION));
            }
        });
        if crate::startup::history_off() {
            hint(ui, T::MemoryOnly.get());
        }
        match &self.status {
            _ if self.loading => {
                ui.label(RichText::new(T::Loading.get()).color(TEXT_DIM).size(crate::theme::CAPTION));
            }
            Some(s) if !s.lists.is_empty() => {
                for (territory, issued, verified) in &s.lists {
                    let when = issued.map(crate::signatures::date).unwrap_or_else(|| "?".into());
                    let how = if *verified { T::ListVerified.get() } else { T::ListPinned.get() };
                    let color = if *verified { *TEXT_DIM } else { *WARN };
                    ui.label(RichText::new(format!("{} · {how}", T::ListLine.fill(&[territory, &when]))).color(color).size(crate::theme::CAPTION));
                }
                if !s.problems.is_empty() {
                    ui.label(RichText::new(T::ListProblems.get()).color(TEXT_DIM).size(crate::theme::CAPTION));
                    for p in s.problems.iter().take(8) {
                        ui.add(egui::Label::new(RichText::new(format!("• {p}")).color(TEXT_DIM).size(crate::theme::CAPTION)).wrap());
                    }
                }
            }
            Some(s) => {
                ui.label(RichText::new(T::NoLists.get()).color(TEXT_DIM).size(crate::theme::CAPTION));
                for p in s.problems.iter().take(4) {
                    ui.add(egui::Label::new(RichText::new(format!("• {p}")).color(TEXT_DIM).size(crate::theme::CAPTION)).wrap());
                }
            }
            None => {}
        }
    }
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.add(egui::Label::new(RichText::new(title.to_uppercase()).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false));
    ui.add_space(2.0);
}

fn label(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(TEXT)).selectable(false));
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(crate::theme::CAPTION).color(TEXT_DIM)).selectable(false).wrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_default_offline() {
        let d = TrustConfig::default();
        assert!(!d.online, "offline by default");
        assert_eq!(d.revocation, Revocation::WhenAvailable);
        assert!(!d.eu_lists);
        let c = TrustConfig {
            revocation: Revocation::Required,
            online: true,
            eu_lists: true,
            roots_dir: Some(PathBuf::from("C:/certs")),
            tsa_url: "https://tsa.example.hr/".into(),
            tsa_user: "ana\nx".into(),
        };
        let back = TrustConfig::parse(&c.format());
        assert_eq!(back.tsa_user, "anax", "no line breaks in the file");
        assert_eq!((back.revocation, back.online, back.eu_lists, back.roots_dir.clone()), (c.revocation, true, true, c.roots_dir.clone()));
        assert_eq!(TrustConfig::parse("garbage\nonline=maybe\nrevocation=purple"), TrustConfig::default());
    }

    #[test]
    fn the_policy_follows_the_settings() {
        let p = policy_for(&TrustConfig::default(), (Vec::new(), None));
        assert!(!p.online && p.fetcher.is_none(), "nothing is fetched by default");
        assert_eq!(p.revocation, RevocationMode::SoftFail);
        let c = TrustConfig { online: true, revocation: Revocation::Off, ..Default::default() };
        let p = policy_for(&c, (vec![Anchor { cert: vec![1], source: TrustSource::Aatl }], None));
        assert!(p.online && p.fetcher.is_some());
        assert_eq!(p.revocation, RevocationMode::Off);
        assert_eq!(p.anchors.len(), 1);
        assert!(tsa_url_ok("https://tsa.example.hr/x"));
        assert!(!tsa_url_ok("ftp://tsa.example.hr/"));
        assert!(!tsa_url_ok("https://u:p@tsa.example.hr/"), "credentials do not go into the address");
        // Tests never read or write the user's files.
        assert!(trust_dir().is_none() && config_file().is_none());
    }
}
