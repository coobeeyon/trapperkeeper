//! The model that turns a text into a vector, so that texts with a similar
//! meaning have similar vectors. It runs in this process and reads local files.
//!
//! This is the only file that knows the engine, and how the model wants its input:
//! the settings are those of bge-small-en-v1.5.
use rten::{Model as Net, NodeId, RunOptions, ThreadPool, Value};
use rten_tensor::{prelude::*, NdTensor};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokenizers::Tokenizer;

const NET: &str = "model.onnx";
const TOKENIZER: &str = "tokenizer.json";
/// Increase this when `Runner` makes another vector from the same files and text.
const VERSION: u32 = 1;
const QUERY: &str = "Represent this sentence for searching relevant passages: ";
/// The most tokens the model takes.
const TOKENS: usize = 512;

pub type Digest32 = [u8; 32];

/// What the system says about the file of a known digest: device, number, size,
/// and when it last changed, which no program can set.
pub type Stat = [u64; 5];

/// The digest of the net's file, remembered because it takes long to compute.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Known {
    pub stat: Stat,
    pub digest: Digest32,
}

/// The files of a model.
pub struct Files {
    folder: PathBuf,
    tokenizer: Vec<u8>,
    /// The net's file when it was opened, however new it was then.
    opened: Stat,
    /// Vectors from models that differ in this must not be compared.
    pub identity: Digest32,
    /// To be saved for next time. All zero if the file is too new to be sure.
    pub known: Known,
}

fn stat(path: &Path) -> std::io::Result<Stat> {
    let meta = path.metadata()?;
    let (seconds, nanos) = (meta.ctime() as u64, meta.ctime_nsec() as u64);
    Ok([meta.dev(), meta.ino(), meta.len(), seconds, nanos])
}

fn read_error(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("cannot read {}: {e}", path.display())
}

impl Files {
    pub fn open(folder: &Path, known: Known) -> Result<Self, String> {
        let path = folder.join(TOKENIZER);
        let tokenizer = std::fs::read(&path).map_err(read_error(&path))?;
        let path = folder.join(NET);
        let now = stat(&path).map_err(read_error(&path))?;
        let known = if known.stat == now {
            known
        } else {
            let mut file = File::open(&path).map_err(read_error(&path))?;
            let mut hash = Sha256::new();
            let mut buffer = vec![0; 1024 * 1024];
            loop {
                match file.read(&mut buffer).map_err(read_error(&path))? {
                    0 => break,
                    n => hash.update(&buffer[..n]),
                }
            }
            // A change right after this could leave the same time on the file.
            let changed = UNIX_EPOCH + Duration::from_secs(now[3]);
            let age = SystemTime::now().duration_since(changed);
            let settled = age.is_ok_and(|age| age > Duration::from_secs(2));
            Known {
                stat: if settled { now } else { Stat::default() },
                digest: hash.finalize().into(),
            }
        };
        let identity = Sha256::new()
            .chain_update(VERSION.to_le_bytes())
            .chain_update(input("names", "text"))
            .chain_update(known.digest)
            .chain_update(Sha256::digest(&tokenizer));
        Ok(Self {
            folder: folder.into(),
            tokenizer,
            opened: now,
            identity: identity.finalize().into(),
            known,
        })
    }

    pub fn tokenizer(&self) -> Result<Tokenizer, String> {
        let mut tokenizer = Tokenizer::from_bytes(&self.tokenizer)
            .map_err(|e| format!("cannot use {TOKENIZER}: {e}"))?;
        tokenizer.with_padding(None);
        // Cannot fail without a limit.
        let _ = tokenizer.with_truncation(None);
        Ok(tokenizer)
    }

    pub fn load(&self, tokenizer: Tokenizer) -> Result<Model, String> {
        let path = self.folder.join(NET);
        // `identity` must be that of the net in use.
        let same = || match stat(&path).map_err(read_error(&path))? == self.opened {
            true => Ok(()),
            false => Err(format!("{NET} was replaced just now")),
        };
        same()?;
        let net = Net::load_file(&path).map_err(|e| format!("cannot use {NET}: {e}"))?;
        same()?;
        let ids = net.node_id("input_ids");
        Ok(Model {
            ids: ids.map_err(|e| format!("cannot use {NET}: {e}"))?,
            mask: net.find_node("attention_mask"),
            types: net.find_node("token_type_ids"),
            output: *net.output_ids().first().ok_or("the model has no output")?,
            net,
            tokenizer,
        })
    }
}

pub struct Model {
    net: Net,
    ids: NodeId,
    mask: Option<NodeId>,
    types: Option<NodeId>,
    output: NodeId,
    pub tokenizer: Tokenizer,
}

/// Runs a model on one thread. Several can use the same model side by side.
pub struct Runner<'a> {
    model: &'a Model,
    pool: Arc<ThreadPool>,
}

impl Model {
    pub fn runner(&self) -> Runner<'_> {
        Runner {
            model: self,
            pool: Arc::new(ThreadPool::with_num_threads(1)),
        }
    }
}

impl Runner<'_> {
    /// The vector of a search.
    pub fn query(&self, query: &str) -> Result<Vec<f32>, String> {
        self.vector(&format!("{QUERY}{query}"))
    }

    /// The vector of a passage, with the names of its page and section.
    pub fn passage(&self, names: &str, text: &str) -> Result<Vec<f32>, String> {
        self.vector(&input(names, text))
    }

    /// A vector of length 1.
    fn vector(&self, text: &str) -> Result<Vec<f32>, String> {
        let model = self.model;
        let tokens = model.tokenizer.encode(text, true);
        let tokens = tokens.map_err(|e| e.to_string())?;
        let mut ids: Vec<_> = tokens.get_ids().iter().map(|id| *id as i32).collect();
        if ids.len() > TOKENS {
            // The last one marks the end.
            ids.drain(TOKENS - 1..ids.len() - 1);
        }
        let row = |values: Vec<i32>| Value::from(NdTensor::from_data([1, values.len()], values));
        let length = ids.len();
        let mut inputs = vec![(model.ids, row(ids).into())];
        inputs.extend(model.mask.map(|id| (id, row(vec![1; length]).into())));
        inputs.extend(model.types.map(|id| (id, row(vec![0; length]).into())));
        let mut options = RunOptions::default();
        options.thread_pool = Some(self.pool.clone());
        let [output] = model
            .net
            .run_n(inputs, [model.output], Some(options))
            .map_err(|e| e.to_string())?;
        let states: NdTensor<f32, 3> = output
            .try_into()
            .map_err(|_| "the model gives no vector for each token")?;
        // The state of the first token stands for the whole text.
        let [texts, tokens, _] = states.shape();
        if texts != 1 || tokens == 0 {
            return Err("the model gives no vector for each token".into());
        }
        let mut vector = states.slice((0, 0)).to_vec();
        let length = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !(length.is_finite() && length > 0.0) {
            return Err("the model gives vectors without a direction".into());
        }
        vector.iter_mut().for_each(|x| *x /= length);
        Ok(vector)
    }
}

/// What the model gets to read for a passage.
pub fn input(names: &str, text: &str) -> String {
    format!("{names}\n{text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_net_replaced_after_it_was_identified_is_not_used() {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(folder.path().join(name), text);
        write(TOKENIZER, r#"{"version":"1.0","model":{"type":"WordLevel","vocab":{"[UNK]":0},"unk_token":"[UNK]"}}"#).unwrap();
        write(NET, "net A").unwrap();
        let files = Files::open(folder.path(), Known::default()).unwrap();
        // Too new for its digest to be remembered, which must not matter here.
        assert_eq!(files.known.stat, Stat::default());
        let load = || files.load(files.tokenizer().unwrap()).err().unwrap();
        assert!(load().starts_with("cannot use model.onnx"), "{}", load());
        write("new", "net B").unwrap();
        std::fs::rename(folder.path().join("new"), folder.path().join(NET)).unwrap();
        assert_eq!(load(), "model.onnx was replaced just now");
    }
}
