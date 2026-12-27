//! `panoptikon-signer`: shows an operator what a device is about to do, and signs an approval.
//!
//! ```text
//! panoptikon-signer --dir DIR init
//! panoptikon-signer --dir DIR public-key
//! panoptikon-signer --dir DIR device enroll --device-id ID --public-key KEY
//! panoptikon-signer --dir DIR device list
//! panoptikon-signer --dir DIR device remove --device-id ID
//! panoptikon-signer --dir DIR inspect --request FILE
//! panoptikon-signer --dir DIR sign --request FILE [--expected-document-digest SHA256]
//!                                  [--output FILE] [--yes]
//! panoptikon-signer digest --document FILE
//! ```
//!
//! Core serves the pages of an operator, so a Core that somebody else controls can show one
//! change and ask for a signature of another one. This program does not believe Core. It shows
//! only a plan with a valid signature of a device whose key the operator has pinned here, and it
//! signs only a statement about exactly this plan, see [`request`].
//!
//! It opens no connection. Core or the operator brings the [request](request::Request) in a file,
//! and the approval goes back to Core, which can do nothing with it but hand it to the device.
//!
//! It belongs on a machine that Core cannot write to. Next to Core, under the same user, it
//! protects nothing, because that user can read the key.
//!
//! It shows the values of the change from the `state_diff` that the device has signed. So Core
//! cannot put other values into a field that the operator wants to change anyway without being
//! seen. A plan can be without a `state_diff`, from an older device or for a change that is too
//! long, and Core decides how long a change is. `sign` refuses such a plan, unless the operator has
//! the document from somewhere else and gives its digest. `digest` computes it from their copy.

pub mod request;
pub mod store;

use std::fmt::Write as _;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{anyhow, ensure, Context, Result};
use clap::{Parser, Subcommand};
use routerd_engine::canonical::digest;
use routerd_engine::PublicKey;
use routerd_protocol::common::{Sha256, Uuid};
use routerd_protocol::desired_state::DesiredState;
use routerd_protocol::transaction::ApprovalPurpose;

use crate::exact::{decode_exact, Shown};
use crate::files::{open_named, Directory};
use request::{word, Request, Verified, MAX_REQUEST};
use store::{enroll_device, init, remove_device, Device, Devices, SignerDir};

const NAME_TAKEN: &str = "there is something with the name of the output, which is left as it is";
const NO_DEVICE: &str = "No device is pinned, so nothing can be signed.\n";

#[derive(Debug, Subcommand)]
enum Action {
    /// Make a private key for the operator, and the signer directory if it is missing. A key that
    /// is there already is left as it is, and that is an error. Prints the ID and the public key
    Init,
    /// Show the ID and the public key of the operator, to enroll the key on a device with
    /// `panoptikon-routerd ctl --offline approver enroll`
    PublicKey,
    /// Show or change which devices this signer knows
    #[command(subcommand)]
    Device(DeviceAction),
    /// Check a request and show its plan. Signs nothing
    Inspect {
        /// JSON file with the plan that the device has signed, and the statement to sign
        #[arg(long, value_name = "FILE")]
        request: PathBuf,
    },
    /// Check a request, show its plan, ask, and write the signed approval as JSON
    Sign {
        /// JSON file with the plan that the device has signed, and the statement to sign
        #[arg(long, value_name = "FILE")]
        request: PathBuf,
        /// New file for the approval, in a directory that belongs to this user and that nobody
        /// else can write to [default: the standard output]
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// Digest of the document that the operator expects: SHA-256 of its canonical JSON (RFC
        /// 8785). `digest` computes it from a document, which must not come from Core. Another
        /// document is refused. Needed if the device has sent no differences, also with --yes
        #[arg(long, value_name = "SHA256", value_parser = sha256)]
        expected_document_digest: Option<Sha256>,
        /// Sign without a question. For tests: nobody has looked at the plan then
        #[arg(long)]
        yes: bool,
    },
    /// Print the digest of a document for `sign --expected-document-digest`: SHA-256 of its
    /// canonical JSON (RFC 8785), as the device computes it. It proves something only if the
    /// document does not come from Core. Needs no --dir
    Digest {
        /// JSON file with the desired state, and nothing else
        #[arg(long, value_name = "FILE")]
        document: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum DeviceAction {
    /// Trust plans that are signed with this key. Get both values on the console of the device
    /// and not from Core: `panoptikon-routerd ctl --offline device-key` prints the ID of the
    /// device, the ID of its key and the key
    Enroll {
        #[arg(long, value_name = "ID", value_parser = device_id)]
        device_id: Uuid,
        /// Ed25519 public key, 32 bytes in base64
        #[arg(long, value_name = "KEY", value_parser = public_key)]
        public_key: PublicKey,
    },
    /// Show the ID of each device, and the ID and the public half of its key
    List,
    /// Trust no more plans of this device
    Remove {
        #[arg(long, value_name = "ID", value_parser = device_id)]
        device_id: Uuid,
    },
}

fn public_key(text: &str) -> Result<PublicKey, String> {
    PublicKey::try_from(text.to_owned()).map_err(|error| error.message)
}

fn sha256(text: &str) -> Result<Sha256, String> {
    Sha256::new(text).map_err(|_| "expected 64 lowercase hexadecimal digits".to_owned())
}

fn device_id(text: &str) -> Result<Uuid, String> {
    Uuid::new(text).map_err(|_| "expected a lowercase UUID".to_owned())
}

/// Check a plan that a device has signed, show it and sign an approval for it. It does not
/// connect to anything.
#[derive(Debug, Parser)]
#[command(name = "panoptikon-signer", version)]
struct Cli {
    /// Directory with the key of the operator and the keys of the devices. Only this user can
    /// have access to it. Everything but `digest` needs it
    #[arg(long, value_name = "DIR")]
    dir: Option<PathBuf>,

    #[command(subcommand)]
    action: Action,
}

fn write_out(text: &str) -> Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .context("cannot write the output")
}

fn write_note(text: &str) -> Result<()> {
    let mut out = io::stderr().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .context("cannot write to the terminal")
}

/// Read a file that somebody else can have made. `what` is its name in an error.
fn read_named(path: &Path, what: &str) -> Result<Vec<u8>> {
    let file = open_named(path).with_context(|| format!("cannot open the {what}"))?;
    let cannot_read = || format!("cannot read the {what}");
    let found = file.metadata().with_context(cannot_read)?;
    ensure!(found.is_file(), "the {what} is not a file");
    ensure!(found.len() <= MAX_REQUEST, "the {what} is too long");
    // It can grow meanwhile.
    let mut text = Vec::new();
    file.take(MAX_REQUEST + 1)
        .read_to_end(&mut text)
        .with_context(cannot_read)?;
    ensure!(text.len() as u64 <= MAX_REQUEST, "the {what} is too long");
    Ok(text)
}

fn read_request(path: &Path) -> Result<Request> {
    Request::decode(&read_named(path, "request")?)
}

/// The digest that a device has for this document. A file that means something else to a device
/// than to another reader has none.
fn document_digest(text: &[u8]) -> Result<Sha256> {
    let writer = "the canonical JSON of the contract has";
    let document: DesiredState = decode_exact(text, "a desired state document", writer)?;
    digest(&document).map_err(|error| anyhow!("{}", Shown(&error.message)))
}

/// A new file for the approval.
struct Output {
    directory: Directory,
    name: String,
}

impl Output {
    /// Look at the place before anybody is asked.
    fn new(path: &Path, signer: &SignerDir) -> Result<Self> {
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.context("--output does not name a file")?.to_owned();
        let above = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty());
        let directory = Directory::open(above.unwrap_or(Path::new(".")))
            .context("cannot use the directory of the output")?;
        ensure!(
            !signer.is(&directory)?,
            "every name in the signer directory means something, use another directory"
        );
        let names = directory.names();
        let names = names.context("cannot read the directory of the output")?;
        ensure!(!names.contains(&name), NAME_TAKEN);
        Ok(Self { directory, name })
    }

    /// Another process can have made a file with this name since then.
    fn write(&self, text: &str) -> Result<()> {
        self.directory
            .create_new(&self.name, text.as_bytes())
            .map_err(|error| match error.kind() {
                io::ErrorKind::AlreadyExists => anyhow!(NAME_TAKEN),
                _ => anyhow!(error).context("the approval may be there or not"),
            })
    }
}

/// Whether the next line is exactly the word for this purpose.
fn agrees(answer: impl BufRead, purpose: ApprovalPurpose) -> io::Result<bool> {
    let mut line = String::new();
    answer.take(64).read_line(&mut line)?;
    // Without the end of the line somebody was cut off.
    let typed = line.strip_suffix('\n');
    Ok(typed.is_some_and(|typed| typed.trim() == word(purpose)))
}

/// Ask the person at the terminal.
fn ask(verified: &Verified) -> Result<()> {
    let word = word(verified.purpose());
    write_note(&format!(
        "\nType `{word}` to sign this, or anything else to refuse: "
    ))?;
    let agreed = agrees(io::stdin().lock(), verified.purpose());
    ensure!(
        agreed.context("cannot read the answer")?,
        "not signed: the answer was not `{word}`"
    );
    Ok(())
}

fn sign(
    dir: &Path,
    request: &Path,
    expected: Option<&Sha256>,
    output: Option<&Path>,
    yes: bool,
) -> Result<()> {
    let signer = SignerDir::open(dir)?;
    // First, so that nobody reads a plan for nothing.
    let key = signer.operator_key()?;
    let output = output.map(|path| Output::new(path, &signer)).transpose()?;
    let verified = read_request(request)?.verify(&signer.devices()?)?;
    // Before the question, because no answer to it is enough.
    verified.check_document(expected)?;
    // A pipe cannot agree, and whoever does not see the plan cannot either.
    ensure!(
        yes || (io::stdin().is_terminal() && io::stderr().is_terminal()),
        "not signed: an operator has to see the plan and to agree, and there is no terminal. \
         Only a test uses --yes"
    );
    write_note(&verified.summary()?)?;
    if yes {
        write_note("\nSigned without a question, because of --yes\n")?;
    } else {
        ask(&verified)?;
    }
    let approval = verified.sign(&key, expected)?;
    let mut text = serde_json::to_string(&approval).context("cannot encode the approval")?;
    text.push('\n');
    match output {
        Some(output) => output.write(&text),
        None => write_out(&text),
    }
}

fn list(devices: &Devices) -> Result<String> {
    let mut text = String::new();
    for Device {
        device_id,
        public_key,
    } in devices.iter()
    {
        writeln!(text, "{device_id} {} {public_key}", public_key.key_id())?;
    }
    if text.is_empty() {
        text.push_str(NO_DEVICE);
    }
    Ok(text)
}

fn device(dir: &Path, action: DeviceAction) -> Result<String> {
    Ok(match action {
        DeviceAction::Enroll {
            device_id,
            public_key,
        } => {
            let key_id = public_key.key_id().clone();
            let device = Device {
                device_id: device_id.clone(),
                public_key,
            };
            if enroll_device(dir, device)? {
                format!(
                    "Pinned {key_id} for device {device_id}. Compare this ID with the one that \
                     `ctl --offline device-key` shows on the device.\n"
                )
            } else {
                format!("{key_id} is pinned for device {device_id} already.\n")
            }
        }
        DeviceAction::List => list(&SignerDir::open(dir)?.devices()?)?,
        DeviceAction::Remove { device_id } => {
            remove_device(dir, &device_id)?;
            format!("Removed device {device_id}.\n")
        }
    })
}

fn run(cli: Cli) -> Result<()> {
    if let Action::Digest { document } = &cli.action {
        let digest = document_digest(&read_named(document, "document")?)?;
        return write_out(&format!("{digest}\n"));
    }
    let dir = &cli.dir.context("--dir is missing")?;
    let text = match cli.action {
        // Done above.
        Action::Digest { .. } => return Ok(()),
        Action::Init => {
            let key = init(dir)?;
            let public = key.public();
            format!("{} {public}\n", public.key_id())
        }
        Action::PublicKey => {
            let key = SignerDir::open(dir)?.operator_key()?;
            let public = key.public();
            format!("{} {public}\n", public.key_id())
        }
        Action::Device(action) => device(dir, action)?,
        Action::Inspect { request } => {
            let devices = SignerDir::open(dir)?.devices()?;
            read_request(&request)?.verify(&devices)?.summary()?
        }
        Action::Sign {
            request,
            expected_document_digest: expected,
            output,
            yes,
        } => return sign(dir, &request, expected.as_ref(), output.as_deref(), yes),
    };
    write_out(&text)
}

pub fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Without a terminal nobody reads it.
            let _ = write_note(&format!("{error:#}\n"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_word_for_this_purpose_is_a_yes() {
        use ApprovalPurpose::{Apply, Confirm};
        let agrees = |answer: &str, purpose| agrees(answer.as_bytes(), purpose).unwrap();
        for (answer, purpose) in [("confirm\n", Confirm), ("apply\r\n", Apply)] {
            assert!(agrees(answer, purpose), "{answer:?}");
        }
        for answer in [
            "",
            "\n",
            "y\n",
            "yes\n",
            "confirm",
            "Confirm\n",
            "confirm it\n",
        ] {
            assert!(!agrees(answer, Confirm), "{answer:?}");
        }
        assert!(!agrees("apply\n", Confirm) && !agrees("confirm\n", Apply));
        let long = format!("{}confirm\n", " ".repeat(64));
        assert!(!agrees(&long, Confirm));
    }

    #[test]
    fn a_digest_is_the_one_of_the_engine_whatever_the_file_looks_like() {
        let document = crate::base::document(&crate::base::linux_json());
        let expected = digest(&document).unwrap();
        let value = serde_json::to_value(&document).unwrap();
        for text in [value.to_string(), format!("\n{value:#}\n")] {
            assert_eq!(document_digest(text.as_bytes()).unwrap(), expected);
        }
        let mut other = value.clone();
        other["resources"]["dhcp.v4"]["scopes"][0]["lease_seconds"] = 3601.into();
        assert_ne!(
            document_digest(other.to_string().as_bytes()).unwrap(),
            expected
        );

        let mut unknown = value.clone();
        unknown["more"] = 1.into();
        let twice = value.to_string().replacen('{', "{\"schema\":\"x\",", 1);
        // For serde this is the same struct.
        let fields = serde_json::json!([value["schema"], value["requires"], value["resources"]]);
        for bad in [
            unknown.to_string(),
            twice,
            fields.to_string(),
            format!("{value} {value}"),
            "{}".to_owned(),
            String::new(),
        ] {
            assert!(document_digest(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_digest_needs_no_directory() {
        let run = |arguments: &[&str]| {
            let name = ["panoptikon-signer"];
            run(Cli::try_parse_from(name.iter().chain(arguments)).unwrap())
        };
        for arguments in [&["init"][..], &["public-key"], &["device", "list"]] {
            let error = run(arguments).unwrap_err().to_string();
            assert!(error.contains("--dir is missing"), "{error}");
        }
        let error = run(&["digest", "--document", "/"]).unwrap_err().to_string();
        assert_eq!(error, "the document is not a file");
    }

    #[test]
    fn the_command_line_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
