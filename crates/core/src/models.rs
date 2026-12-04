//! Catalogo dei modelli Whisper ufficiali (formato GGML di whisper.cpp) e loro download.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use crate::Cancelled;

/// Indirizzo base del repository ufficiale dei modelli di whisper.cpp.
const BASE_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

/// Variabile d'ambiente che sostituisce la cartella predefinita dei modelli.
pub const MODELS_DIR_ENV: &str = "TRASCRITTORE_MODELS_DIR";

/// Un modello Whisper scaricabile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelInfo {
    /// Identificativo breve (es. `small`).
    pub id: &'static str,
    /// Descrizione in italiano.
    pub description: &'static str,
    /// Dimensione approssimativa del file in byte.
    pub size_bytes: u64,
}

/// Modello proposto di default: ottimo compromesso tra qualità e velocità.
pub const DEFAULT_MODEL_ID: &str = "large-v3-turbo-q5_0";

/// Modelli ufficiali, dal più leggero al più accurato.
///
/// Le varianti «compresse» (quantizzate q5) occupano circa un terzo dello spazio, si caricano
/// prima e sono più veloci, con una perdita di qualità minima.
pub const MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "tiny-q5_1",
        description: "Tiny compresso: il più leggero e veloce, qualità bassa",
        size_bytes: 32_152_673,
    },
    ModelInfo {
        id: "tiny",
        description: "Tiny: velocissimo, qualità bassa",
        size_bytes: 77_691_713,
    },
    ModelInfo {
        id: "base-q5_1",
        description: "Base compresso: molto veloce, qualità discreta",
        size_bytes: 59_707_625,
    },
    ModelInfo {
        id: "base",
        description: "Base: veloce, qualità discreta",
        size_bytes: 147_951_465,
    },
    ModelInfo {
        id: "small-q5_1",
        description: "Small compresso: veloce, buona qualità",
        size_bytes: 190_085_487,
    },
    ModelInfo {
        id: "small",
        description: "Small: buon equilibrio tra velocità e qualità",
        size_bytes: 487_601_967,
    },
    ModelInfo {
        id: "medium-q5_0",
        description: "Medium compresso: qualità alta",
        size_bytes: 539_212_467,
    },
    ModelInfo {
        id: "medium",
        description: "Medium: qualità alta, lento",
        size_bytes: 1_533_763_059,
    },
    ModelInfo {
        id: "large-v3-turbo-q5_0",
        description: "Large v3 Turbo compresso: qualità ottima, consigliato",
        size_bytes: 574_041_195,
    },
    ModelInfo {
        id: "large-v3-turbo",
        description: "Large v3 Turbo: qualità ottima",
        size_bytes: 1_624_555_275,
    },
    ModelInfo {
        id: "large-v3",
        description: "Large v3: qualità massima, molto lento",
        size_bytes: 3_095_033_483,
    },
];

impl ModelInfo {
    /// Nome del file del modello (es. `ggml-small.bin`).
    pub fn file_name(&self) -> String {
        format!("ggml-{}.bin", self.id)
    }

    /// Indirizzo di download.
    pub fn url(&self) -> String {
        format!("{BASE_URL}/{}", self.file_name())
    }

    /// Percorso del modello nella cartella dei modelli.
    pub fn path(&self) -> Result<PathBuf> {
        Ok(models_dir()?.join(self.file_name()))
    }

    /// `true` se il modello è già stato scaricato.
    pub fn is_downloaded(&self) -> bool {
        self.path().map(|p| p.is_file()).unwrap_or(false)
    }
}

/// Cerca un modello del catalogo per identificativo.
pub fn find(id: &str) -> Option<&'static ModelInfo> {
    MODELS.iter().find(|m| m.id.eq_ignore_ascii_case(id))
}

/// Cartella in cui sono conservati i modelli (creata se manca).
///
/// In ordine di priorità: la variabile d'ambiente [`MODELS_DIR_ENV`]; in modalità portable
/// `dati\modelli` accanto al programma (vedi [`crate::paths`]); altrimenti, su Windows,
/// `%LOCALAPPDATA%\Trascrittore\data\models` (Linux: `~/.local/share/trascrittore/models`;
/// macOS: `~/Library/Application Support/Trascrittore/models`).
pub fn models_dir() -> Result<PathBuf> {
    models_dir_for(std::env::var_os(MODELS_DIR_ENV), crate::paths::portable_data_dir())
}

/// Come [`models_dir`], con il valore della variabile d'ambiente e la cartella portable indicati.
fn models_dir_for(env: Option<OsString>, portable: Option<&Path>) -> Result<PathBuf> {
    let dir = match env {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => crate::paths::default_models_dir_for(portable)?,
    };
    fs::create_dir_all(&dir).with_context(|| {
        format!(
            "Impossibile creare la cartella dei modelli «{}».",
            dir.display()
        )
    })?;
    Ok(dir)
}

/// Formatta una dimensione in byte in italiano (es. "574 MB", "1,6 GB").
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB).replace('.', ",")
    } else if b >= MB {
        format!("{:.0} MB", b / MB)
    } else {
        format!("{:.0} kB", b / 1000.0)
    }
}

/// Scarica un modello nella cartella dei modelli e ne restituisce il percorso.
///
/// Il file viene scritto come `.part` e rinominato solo a download completato e verificato.
/// `progress` riceve i byte scaricati e, se noto, il totale.
pub fn download(
    model: &ModelInfo,
    progress: impl FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let dest = model.path()?;
    download_url(&model.url(), &dest, progress, cancel)?;
    Ok(dest)
}

/// Parametri dei download a blocchi.
#[derive(Debug, Clone, Copy)]
struct Transfer {
    /// Byte chiesti a ogni richiesta (intestazione `Range`).
    chunk_bytes: u64,
    /// Tempo massimo per ricevere un blocco: oltre, la connessione è considerata bloccata.
    chunk_timeout: Duration,
    /// Tentativi consecutivi senza progressi prima di rinunciare.
    attempts: u32,
    /// Attesa dopo il primo errore; raddoppia a ogni tentativo.
    retry_delay: Duration,
    /// Dimensione minima di un file valido.
    min_bytes: u64,
}

/// Blocchi da 16 MB in al massimo 5 minuti: basta una connessione da circa 55 kB/s. Un limite
/// sull'intero file (come il precedente `timeout_recv_body` di 60 secondi) interrompeva ogni
/// download che durava più di un minuto, cioè i modelli grandi.
const TRANSFER: Transfer = Transfer {
    chunk_bytes: 16 << 20,
    chunk_timeout: Duration::from_secs(300),
    attempts: 5,
    retry_delay: Duration::from_secs(2),
    min_bytes: 1_000_000,
};

/// Scarica `url` in `dest`, passando per un file `.part` rinominato solo a download
/// completato. Usata anche per gli encoder Core ML e per i componenti di OpenVINO.
///
/// Il file arriva a blocchi (richieste `Range`): un blocco non riuscito viene ripetuto da dove
/// si è fermato, e se il download fallisce del tutto il file `.part` resta, così la volta
/// successiva riprende dai byte già scaricati. Con l'annullamento il file `.part` viene
/// eliminato.
pub fn download_url(
    url: &str,
    dest: &Path,
    progress: impl FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<()> {
    download_with(url, dest, progress, cancel, TRANSFER)
}

/// Byte salvati finora e dimensione totale, se già nota.
struct Transferred {
    downloaded: u64,
    total: Option<u64>,
}

/// Esito di una richiesta.
enum Chunk {
    /// Blocco ricevuto, il file non è ancora completo.
    More,
    /// File completo.
    Done,
}

fn download_with(
    url: &str,
    dest: &Path,
    mut progress: impl FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
    transfer: Transfer,
) -> Result<()> {
    let mut partial = dest.as_os_str().to_owned();
    partial.push(".part");
    let partial = PathBuf::from(partial);

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(transfer.chunk_timeout))
        .http_status_as_error(false)
        .user_agent(format!("{}/{}", crate::APP_NAME, crate::APP_VERSION))
        .build()
        .into();

    // Un download interrotto riprende dai byte già salvati nel file `.part`.
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&partial)
        .with_context(|| format!("Impossibile creare il file «{}».", partial.display()))?;
    let mut state = Transferred { downloaded: file.metadata()?.len(), total: None };
    let mut failures = 0;
    let result: Result<()> = loop {
        if cancel.load(Ordering::Relaxed) {
            break Err(Cancelled.into());
        }
        let before = state.downloaded;
        match fetch_chunk(&agent, url, &mut file, &mut state, &mut progress, cancel, transfer) {
            Ok(Chunk::More) => failures = 0,
            Ok(Chunk::Done) => break Ok(()),
            Err(e) if crate::is_cancelled(&e) => break Err(e),
            Err(e) => {
                // Si contano solo i tentativi che non hanno portato nessun byte.
                failures = if state.downloaded > before { 1 } else { failures + 1 };
                if failures >= transfer.attempts {
                    break Err(anyhow!(
                        "Download interrotto: {e:#}. Controlla la connessione a Internet e riprova: il download riprenderà da dove si è fermato."
                    ));
                }
                let delay = transfer.retry_delay * 2u32.pow(failures - 1);
                if wait(delay, cancel) {
                    break Err(Cancelled.into());
                }
            }
        }
    };
    drop(file);

    if let Err(e) = result {
        if crate::is_cancelled(&e) {
            let _ = fs::remove_file(&partial);
        }
        return Err(e);
    }
    let size = fs::metadata(&partial)?.len();
    let check = match state.total {
        Some(total) if size != total => {
            Err(anyhow!("Download incompleto: ricevuti {size} byte su {total}."))
        }
        _ if size < transfer.min_bytes => Err(anyhow!(
            "Il file scaricato è troppo piccolo: il server non ha inviato il file atteso."
        )),
        _ => Ok(()),
    };
    if let Err(e) = check {
        let _ = fs::remove_file(&partial);
        return Err(e);
    }
    fs::rename(&partial, dest)
        .with_context(|| format!("Impossibile salvare il file in «{}».", dest.display()))
}

/// Chiede il blocco che inizia dopo i byte già salvati e lo aggiunge al file.
fn fetch_chunk(
    agent: &ureq::Agent,
    url: &str,
    file: &mut File,
    state: &mut Transferred,
    progress: &mut impl FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
    transfer: Transfer,
) -> Result<Chunk> {
    let start = state.downloaded;
    let end = start + transfer.chunk_bytes - 1;
    let mut response = agent
        .get(url)
        .header("Range", format!("bytes={start}-{end}"))
        .call()
        .map_err(|e| anyhow!("{e}"))?;
    let content_range = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    match response.status().as_u16() {
        206 => {
            let (first, last, total) = content_range
                .as_deref()
                .and_then(parse_content_range)
                .ok_or_else(|| anyhow!("risposta del server senza un intervallo valido"))?;
            if first != start || last < first {
                bail!("il server ha inviato una parte del file diversa da quella richiesta");
            }
            state.total = Some(total);
            let expected = last - first + 1;
            let received = copy_body(&mut response, file, state, progress, cancel)?;
            if received != expected {
                bail!("blocco incompleto: ricevuti {received} byte su {expected}");
            }
            Ok(if state.downloaded >= total { Chunk::Done } else { Chunk::More })
        }
        200 => {
            // Il server ignora `Range` e invia il file intero: si ricomincia da capo, senza
            // limite al tempo complessivo (altrimenti i file grandi non arriverebbero mai).
            drop(response);
            file.set_len(0)?;
            state.downloaded = 0;
            let mut response = agent
                .get(url)
                .config()
                .timeout_recv_body(None)
                .build()
                .call()
                .map_err(|e| anyhow!("{e}"))?;
            if response.status().as_u16() != 200 {
                bail!("il server ha risposto con il codice {}", response.status().as_u16());
            }
            state.total = response.body().content_length();
            copy_body(&mut response, file, state, progress, cancel)?;
            Ok(Chunk::Done)
        }
        416 => {
            // Richiesta oltre la fine: il file `.part` è già completo o è di un altro file.
            let total = content_range
                .as_deref()
                .and_then(|r| r.rsplit('/').next())
                .and_then(|t| t.trim().parse::<u64>().ok());
            if total == Some(start) {
                state.total = total;
                return Ok(Chunk::Done);
            }
            file.set_len(0)?;
            state.downloaded = 0;
            state.total = None;
            Ok(Chunk::More)
        }
        code => bail!("il server ha risposto con il codice {code}"),
    }
}

/// Copia il corpo della risposta nel file; restituisce i byte ricevuti.
fn copy_body(
    response: &mut ureq::http::Response<ureq::Body>,
    file: &mut File,
    state: &mut Transferred,
    progress: &mut impl FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<u64> {
    let mut reader = response.body_mut().as_reader();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut received = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let n = reader.read(&mut buffer).map_err(|e| anyhow!("{e}"))?;
        if n == 0 {
            return Ok(received);
        }
        file.write_all(&buffer[..n])
            .context("Errore di scrittura su disco: controlla lo spazio libero.")?;
        received += n as u64;
        state.downloaded += n as u64;
        progress(state.downloaded, state.total);
    }
}

/// `Content-Range: bytes INIZIO-FINE/TOTALE` → (inizio, fine, totale).
fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    Some((first.trim().parse().ok()?, last.trim().parse().ok()?, total.trim().parse().ok()?))
}

/// Attende `delay` controllando l'annullamento; restituisce `true` se è stato annullato.
fn wait(delay: Duration, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + delay;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50).min(deadline - Instant::now()));
    }
    cancel.load(Ordering::Relaxed)
}

/// Verifica che un file esista e abbia l'aspetto di un modello GGML.
pub fn validate_model_file(path: &Path) -> Result<()> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("Il file modello «{}» non esiste.", path.display()))?;
    if !metadata.is_file() || metadata.len() < 1_000_000 {
        bail!("Il file «{}» non è un modello Whisper valido.", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    /// Comportamento del server di prova.
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        /// Rispetta `Range`.
        Ranges,
        /// Alla prima richiesta invia metà del blocco e chiude la connessione.
        DropFirst,
        /// Ignora `Range` e invia sempre il file intero.
        NoRanges,
        /// Chiude sempre la connessione senza inviare dati.
        Broken,
    }

    /// Server HTTP minimo su 127.0.0.1; restituisce l'indirizzo e gli inizi degli intervalli
    /// richiesti.
    fn serve(data: Vec<u8>, mode: Server) -> (String, Arc<Mutex<Vec<u64>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/modello.bin", listener.local_addr().unwrap());
        let starts = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&starts);
        let requests = AtomicUsize::new(0);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut range = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        let (a, b) = value.trim().split_once('-').unwrap();
                        range = Some((a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap()));
                    }
                }
                let first_request = requests.fetch_add(1, Ordering::Relaxed) == 0;
                let total = data.len() as u64;
                if let Some((start, _)) = range {
                    seen.lock().unwrap().push(start);
                }
                if mode == Server::Broken {
                    continue;
                }
                let reply = match range {
                    Some((start, _)) if mode != Server::NoRanges && start >= total => format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .into_bytes(),
                    Some((start, end)) if mode != Server::NoRanges => {
                        let end = end.min(total - 1);
                        let body = &data[start as usize..=end as usize];
                        let mut reply = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        let sent = if mode == Server::DropFirst && first_request {
                            body.len() / 2
                        } else {
                            body.len()
                        };
                        reply.extend_from_slice(&body[..sent]);
                        reply
                    }
                    _ => {
                        let mut reply = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                        )
                        .into_bytes();
                        reply.extend_from_slice(&data);
                        reply
                    }
                };
                let _ = stream.write_all(&reply);
            }
        });
        (url, starts)
    }

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    const TEST_TRANSFER: Transfer = Transfer {
        chunk_bytes: 64 * 1024,
        chunk_timeout: Duration::from_secs(10),
        attempts: 3,
        retry_delay: Duration::from_millis(10),
        min_bytes: 0,
    };

    fn fetch(url: &str, dest: &Path) -> Result<()> {
        download_with(url, dest, |_, _| {}, &AtomicBool::new(false), TEST_TRANSFER)
    }

    #[test]
    fn downloads_in_chunks() {
        let data = sample(300_000);
        let (url, starts) = serve(data.clone(), Server::Ranges);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modello.bin");
        fetch(&url, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
        assert_eq!(*starts.lock().unwrap(), vec![0, 65_536, 131_072, 196_608, 262_144]);
        assert!(!dir.path().join("modello.bin.part").exists());
    }

    #[test]
    fn resumes_after_dropped_connection() {
        let data = sample(200_000);
        let (url, starts) = serve(data.clone(), Server::DropFirst);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modello.bin");
        fetch(&url, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
        // Dopo la connessione chiusa a metà del primo blocco si riprende da lì.
        assert_eq!(starts.lock().unwrap()[..2], [0, 32_768]);
    }

    #[test]
    fn resumes_existing_partial_file() {
        let data = sample(150_000);
        let (url, starts) = serve(data.clone(), Server::Ranges);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modello.bin");
        fs::write(dir.path().join("modello.bin.part"), &data[..100_000]).unwrap();
        fetch(&url, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
        assert_eq!(*starts.lock().unwrap(), vec![100_000]);
    }

    #[test]
    fn server_without_ranges_sends_whole_file() {
        let data = sample(100_000);
        let (url, _) = serve(data.clone(), Server::NoRanges);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modello.bin");
        fs::write(dir.path().join("modello.bin.part"), b"vecchi dati").unwrap();
        fetch(&url, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
    }

    #[test]
    fn failed_download_keeps_partial_file_for_resume() {
        let (url, starts) = serve(sample(100_000), Server::Broken);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modello.bin");
        let error = fetch(&url, &dest).unwrap_err().to_string();
        assert!(error.contains("riprenderà"), "{error}");
        assert_eq!(starts.lock().unwrap().len(), TEST_TRANSFER.attempts as usize);
        assert!(!dest.exists());
        assert!(dir.path().join("modello.bin.part").exists());
    }

    #[test]
    fn cancel_removes_partial_file() {
        let (url, _) = serve(sample(100_000), Server::Ranges);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modello.bin");
        let result = download_with(&url, &dest, |_, _| {}, &AtomicBool::new(true), TEST_TRANSFER);
        assert!(crate::is_cancelled(&result.unwrap_err()));
        assert!(!dir.path().join("modello.bin.part").exists());
    }

    #[test]
    fn parses_content_range() {
        assert_eq!(parse_content_range("bytes 1000-1999/32152673"), Some((1000, 1999, 32_152_673)));
        assert_eq!(parse_content_range("bytes */100"), None);
    }

    #[test]
    fn catalog_contains_default() {
        assert!(find(DEFAULT_MODEL_ID).is_some());
        assert_eq!(
            find("small").unwrap().url(),
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin"
        );
    }

    #[test]
    fn lightest_model_comes_first() {
        let lightest = MODELS.iter().min_by_key(|m| m.size_bytes).unwrap();
        assert_eq!(lightest.id, MODELS[0].id);
        assert_eq!(MODELS[0].file_name(), "ggml-tiny-q5_1.bin");
    }

    #[test]
    fn sizes_in_italian() {
        assert_eq!(format_size(574_000_000), "574 MB");
        assert_eq!(format_size(1_620_000_000), "1,6 GB");
    }

    #[test]
    fn portable_models_dir_is_created_in_data_folder() {
        let exe_dir = tempfile::tempdir().unwrap();
        fs::write(exe_dir.path().join(crate::paths::PORTABLE_MARKER), "").unwrap();
        let data = crate::paths::portable_data_dir_in(exe_dir.path()).unwrap();

        let dir = models_dir_for(None, Some(&data)).unwrap();
        assert_eq!(dir, exe_dir.path().join("dati").join("modelli"));
        assert!(dir.is_dir());
        // Una variabile vuota equivale a nessuna variabile.
        assert_eq!(models_dir_for(Some(OsString::new()), Some(&data)).unwrap(), dir);
    }

    #[test]
    fn env_variable_wins_over_portable_mode() {
        let exe_dir = tempfile::tempdir().unwrap();
        let data = exe_dir.path().join("dati");
        let custom = exe_dir.path().join("altri-modelli");
        let dir = models_dir_for(Some(custom.clone().into_os_string()), Some(&data)).unwrap();
        assert_eq!(dir, custom);
        assert!(dir.is_dir());
        assert!(!data.exists());
    }
}
