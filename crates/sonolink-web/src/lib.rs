//! Browser bindings of the Sonolink receiver.
//!
//! The page captures microphone samples and feeds them to [`WebReceiver`];
//! everything else (detection, decoding, integrity check) is `sonolink-core`.

use sonolink_core::packet::Compression;
use sonolink_core::rx::Receiver;
use sonolink_core::session::{hex, ReceivedFile};
use wasm_bindgen::prelude::*;

/// Streaming receiver for one file.
#[wasm_bindgen]
pub struct WebReceiver {
    rx: Receiver,
    file: Option<ReceivedFile>,
    error: Option<String>,
    /// Peak level of the last block pushed, linear (1.0 = full scale).
    peak: f32,
    rms: f32,
}

#[wasm_bindgen]
impl WebReceiver {
    /// `input_rate` is the sample rate of the samples given to [`push`](Self::push).
    #[wasm_bindgen(constructor)]
    pub fn new(input_rate: u32) -> WebReceiver {
        WebReceiver { rx: Receiver::new(input_rate), file: None, error: None, peak: 0.0, rms: 0.0 }
    }

    /// Feed mono samples. Returns `true` once the transfer is over (file or error).
    pub fn push(&mut self, samples: &[f32]) -> bool {
        if self.is_done() {
            return true;
        }
        if !samples.is_empty() {
            let mut peak = 0f32;
            let mut energy = 0f64;
            for &s in samples {
                peak = peak.max(s.abs());
                energy += (s as f64) * (s as f64);
            }
            self.peak = peak;
            self.rms = (energy / samples.len() as f64).sqrt() as f32;
        }
        self.rx.push(samples);
        self.collect();
        self.is_done()
    }

    /// Flush the frame in progress at the end of a finite input (a recording).
    pub fn finish(&mut self) -> bool {
        if !self.is_done() {
            self.rx.finish();
            self.collect();
        }
        self.is_done()
    }

    fn collect(&mut self) {
        match self.rx.take_result() {
            Some(Ok(file)) => self.file = Some(file),
            Some(Err(e)) => self.error = Some(e.to_string()),
            None => {}
        }
    }

    #[wasm_bindgen(js_name = isDone)]
    pub fn is_done(&self) -> bool {
        self.file.is_some() || self.error.is_some()
    }

    /// Reception state as a JSON object (see `status_json`).
    pub fn status(&self) -> String {
        self.status_json()
    }

    #[wasm_bindgen(js_name = fileName)]
    pub fn file_name(&self) -> Option<String> {
        self.file.as_ref().map(|f| f.name.clone())
    }

    #[wasm_bindgen(js_name = fileData)]
    pub fn file_data(&self) -> Option<Vec<u8>> {
        self.file.as_ref().map(|f| f.data.clone())
    }

    #[wasm_bindgen(js_name = fileSha256)]
    pub fn file_sha256(&self) -> Option<String> {
        self.file.as_ref().map(|f| hex(&f.sha256))
    }

    pub fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

impl WebReceiver {
    pub fn status_json(&self) -> String {
        let stats = self.rx.stats();
        let session = self.rx.session();
        let (packets, needed) = session.progress();
        let mut out = String::from("{");
        let mut field = |key: &str, value: String| {
            if out.len() > 1 {
                out.push(',');
            }
            out.push_str(&format!("\"{key}\":{value}"));
        };
        field("elapsed", num(self.rx.elapsed_s()));
        field("peakDb", num(db(self.peak)));
        field("rmsDb", num(db(self.rms)));
        field("frames", stats.frames.to_string());
        field("framesGood", stats.frames_good.to_string());
        field("packets", packets.to_string());
        field("needed", needed.to_string());
        field("cwErr", num(stats.codeword_error_rate()));
        field("ber", num(stats.bit_error_rate()));
        field("snrDb", num(stats.snr_db as f64));
        field("ppm", num(stats.ppm as f64));
        field("profile", opt_str(stats.profile.map(|p| p.name())));
        field("name", opt_str(session.meta().map(|m| m.name.as_str())));
        field("size", session.meta().map_or("null".into(), |m| m.file_size.to_string()));
        field("transferS", stats.transfer_time_s().map_or("null".into(), num));
        field(
            "compressed",
            self.file.as_ref().map_or("null".into(), |f| {
                (f.compression == Compression::Zstd).to_string()
            }),
        );
        let bands: Vec<String> = self
            .rx
            .band_snr()
            .iter()
            .map(|(lo, hi, snr)| format!("[{},{},{}]", num(*lo as f64), num(*hi as f64), num(*snr as f64)))
            .collect();
        field("bands", format!("[{}]", bands.join(",")));
        field("done", self.is_done().to_string());
        field("error", opt_str(self.error.as_deref()));
        out.push('}');
        out
    }
}

fn db(linear: f32) -> f64 {
    20.0 * (linear.max(1e-6) as f64).log10()
}

/// JSON number; non-finite values become `null`.
fn num(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.4}")
    } else {
        "null".into()
    }
}

fn opt_str(v: Option<&str>) -> String {
    match v {
        Some(s) => json_str(s),
        None => "null".into(),
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonolink_core::session::TxSession;
    use sonolink_core::tx::modulate_all;
    use sonolink_core::ProfileId;

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(json_str("a\"b\\c\n"), "\"a\\\"b\\\\c\\u000a\"");
    }

    #[test]
    fn receives_a_file_and_reports_it() {
        let data: Vec<u8> = (0..3000u32).map(|i| (i * 31 % 251) as u8).collect();
        let session = TxSession::from_bytes("essai.bin", &data);
        let samples = modulate_all(session, ProfileId::Normal, 1.5);
        let mut rx = WebReceiver::new(48_000);
        for chunk in samples.chunks(4096) {
            if rx.push(chunk) {
                break;
            }
        }
        rx.finish();
        assert_eq!(rx.error(), None);
        assert_eq!(rx.file_name().as_deref(), Some("essai.bin"));
        assert_eq!(rx.file_data().unwrap(), data);
        let status = rx.status();
        assert!(status.contains("\"done\":true"), "{status}");
        assert!(status.contains("\"profile\":\"normal\""), "{status}");
    }
}
