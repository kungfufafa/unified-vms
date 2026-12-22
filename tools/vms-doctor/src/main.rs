//! `vms-doctor [--simulate] [--folder DIR]`, `vms-doctor checklist [--folder DIR]`,
//! `vms-doctor export [--folder DIR]` and `vms-doctor p2p-profile [--remove]`. See
//! docs/HARDWARE_VALIDATION.md.

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use vms_doctor::cases::{self, CASES};
use vms_doctor::evidence::{self, Commit, Folder};
use vms_doctor::profile;
use vms_doctor::ui::Ui;
use vms_doctor::{SIM_ACCOUNT, SIM_LABEL_CODE, SIM_PASSWORD, SIM_USER, run_case, start_lab};
use vms_security::SecretString;
use vms_simulator::account_service::CODE;

const USAGE: &str = "\
usage: vms-doctor [--simulate] [--folder DIR]   run cases interactively
       vms-doctor checklist [--folder DIR]      list the cases still open on hardware
       vms-doctor export [--folder DIR]         pack the evidence into one file to share
       vms-doctor p2p-profile [--remove]        keep the P2P service identity issued to you
                                                in this computer's secret store

The evidence folder is hardware-evidence in the current folder unless --folder is given.
Passwords are only ever typed at the prompt, never given as arguments.";

struct Console {
    hidden: bool,
}

impl Ui for Console {
    fn say(&mut self, text: &str) {
        println!("{text}");
    }

    fn ask(&mut self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        }
    }

    fn ask_secret(&mut self, prompt: &str) -> Option<SecretString> {
        if self.hidden {
            return rpassword::prompt_password(prompt)
                .ok()
                .map(SecretString::new);
        }
        self.ask(prompt).map(SecretString::new)
    }
}

fn main() -> ExitCode {
    let mut command = None;
    let mut simulate = false;
    let mut remove = false;
    let mut folder = "hardware-evidence".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--simulate" => simulate = true,
            "--folder" => match args.next() {
                Some(dir) => folder = dir,
                None => return usage(),
            },
            "--remove" => remove = true,
            "checklist" | "export" | "p2p-profile" if command.is_none() => command = Some(arg),
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => return usage(),
        }
    }
    if remove && command.as_deref() != Some("p2p-profile") {
        return usage();
    }
    // The vendor adapters log numbers and states, never a password, address or serial.
    tracing_subscriber::fmt()
        .with_env_filter("warn,vms_vendors=info")
        .without_time()
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();
    let folder = Folder::new(folder);
    match command.as_deref() {
        Some("checklist") => checklist(&folder),
        Some("export") => export(&folder),
        Some("p2p-profile") => p2p_profile(remove),
        _ => interactive(&folder, simulate),
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn interactive(folder: &Folder, simulate: bool) -> ExitCode {
    let mut ui = Console {
        hidden: std::io::stdin().is_terminal(),
    };
    println!(
        "Unified VMS hardware validation, vms-doctor {} at commit {}",
        env!("CARGO_PKG_VERSION"),
        Commit::built().as_str()
    );
    println!("Evidence folder: {}", folder.root().display());
    if !ui.hidden {
        println!("Input is not a terminal, so typed passwords cannot be hidden.");
    }
    if std::env::var("UVMS_ENABLE_LEGACY_P2P").as_deref() == Ok("1") && !simulate {
        let store = vms_security::platform_store(&vms_security::default_data_dir());
        if vms_vendors::load_p2p_profile(store.as_ref()).is_err() {
            println!("No P2P service profile found on this computer.");
        }
    }
    let lab = if simulate {
        match start_lab() {
            Ok(lab) => {
                println!(
                    "Simulator running on loopback. Sign in as {SIM_USER} with password \
                     {SIM_PASSWORD}. Its vendor account is {SIM_ACCOUNT} with the same password \
                     and the one-time code {CODE}. Its cameras have the label code \
                     {SIM_LABEL_CODE}. All of it is synthetic and never a real device's."
                );
                Some(lab)
            }
            Err(e) => {
                eprintln!("The simulator could not start: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    loop {
        let records = folder.records().unwrap_or_default();
        println!("\nCases:");
        for case in &CASES {
            println!(
                "  {:<4} {:<72} {}",
                case.id,
                case.title,
                evidence::status(case, &records)
            );
        }
        let Some(answer) = ui.ask("\nCase to run (ID), or q to quit: ") else {
            return ExitCode::SUCCESS;
        };
        let answer = answer.trim();
        if answer.eq_ignore_ascii_case("q") || answer.is_empty() {
            return ExitCode::SUCCESS;
        }
        let Some(case) = cases::find(answer) else {
            println!("No case {answer}.");
            continue;
        };
        match run_case(&mut ui, folder, case, lab.as_ref().map(|l| l.ports)) {
            Ok(Some(_)) => {}
            Ok(None) => return ExitCode::FAILURE,
            Err(e) => {
                eprintln!("The evidence could not be written: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
}

fn p2p_profile(remove: bool) -> ExitCode {
    let mut ui = Console {
        hidden: std::io::stdin().is_terminal(),
    };
    let store = vms_security::platform_store(&vms_security::default_data_dir());
    let done = if remove {
        profile::remove(&mut ui, store.as_ref())
    } else if !ui.hidden {
        eprintln!("Start this from a terminal, so that what you type stays hidden.");
        false
    } else {
        profile::provision(&mut ui, store.as_ref())
    };
    if done {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn checklist(folder: &Folder) -> ExitCode {
    let records = match folder.records() {
        Ok(records) => records,
        Err(e) => {
            eprintln!("The evidence folder could not be read: {e}");
            return ExitCode::FAILURE;
        }
    };
    let open: Vec<_> = CASES
        .iter()
        .filter(|c| !evidence::is_done(c, &records))
        .collect();
    for case in &open {
        println!("{}  {}", case.id, case.title);
        println!("    Expected: {}", case.expected);
        println!("    Status: {}", evidence::status(case, &records));
    }
    println!(
        "\n{} of {} cases are still open on hardware. Simulated runs do not count.",
        open.len(),
        CASES.len()
    );
    ExitCode::SUCCESS
}

fn export(folder: &Folder) -> ExitCode {
    match folder.export() {
        Ok((bundle, path)) => {
            let simulated = bundle.records.iter().filter(|r| r.simulated).count();
            println!(
                "Exported {} records ({simulated} simulated) to {}",
                bundle.records.len(),
                path.display()
            );
            println!("Every file passed the check. The device salt stays in the folder.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Export refused. Nothing was exported. {e}");
            ExitCode::FAILURE
        }
    }
}
