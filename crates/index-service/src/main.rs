//! The index service, and the commands to install, remove and test it.

#[macro_use]
#[path = "../../language.rs"]
mod language;
mod setup;

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use index_service::client::Client;
use index_service::{PIPE, SERVICE_NAME, TEST_PIPE, server};
use search_core::engine::{Engine, State};
use search_core::ntfs;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

fn usage() -> &'static str {
    tr!(
        "\
tunplorer-service install      install and start the service (administrator terminal)
tunplorer-service uninstall    remove the service completely (administrator terminal)
tunplorer-service status       state of the drives
tunplorer-service search TEXT  search
tunplorer-service sizes FOLDER size of the folders in it
tunplorer-service map FOLDER   what takes the most room in it
tunplorer-service bench        measure search times

For testing without installing:
tunplorer-service run H M      run as a normal program for these drives
tunplorer-service --test ...   use status, search, sizes and bench with it",
        "\
tunplorer-service install      Dienst installieren und starten (Admin-Terminal)
tunplorer-service uninstall    Dienst vollständig entfernen (Admin-Terminal)
tunplorer-service status       Zustand der Laufwerke
tunplorer-service search TEXT  suchen
tunplorer-service sizes ORDNER Größe der Ordner darin
tunplorer-service map ORDNER   was darin am meisten Platz belegt
tunplorer-service bench        Suchzeiten messen

Zum Testen ohne Installation:
tunplorer-service run H M      für diese Laufwerke als normales Programm laufen
tunplorer-service --test ...   status, search, sizes und bench dagegen ausführen"
    )
}

/// How often to look for drives that appeared, for example unlocked ones.
const NEW_DRIVES: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let mut arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let test = arguments.first() == Some(&"--test");
    if test {
        arguments.remove(0);
    }
    let text = |e: io::Error| e.to_string();
    let result = match arguments.as_slice() {
        ["service"] => {
            service_dispatcher::start(SERVICE_NAME, ffi_service_main).map_err(|e| e.to_string())
        }
        ["install"] => setup::install(),
        ["uninstall"] => setup::uninstall(),
        ["run", letters @ ..] => run(letters).map_err(text),
        ["status"] => connect(test).and_then(status).map_err(text),
        ["search", query] => connect(test).and_then(|c| search(c, query)).map_err(text),
        ["sizes", folder] => connect(test).and_then(|c| sizes(c, folder)).map_err(text),
        ["map", folder] => connect(test).and_then(|c| map(c, folder)).map_err(text),
        ["bench"] => connect(test).and_then(bench).map_err(text),
        _ => {
            println!("{}", usage());
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{}", trf!("Error: {message}", "Fehler: {message}"));
            ExitCode::FAILURE
        }
    }
}

define_windows_service!(ffi_service_main, service_main);

fn service_main(_: Vec<OsString>) {
    // A thread that dies would leave an index that is never updated again.
    // Windows restarts the whole service instead.
    std::panic::set_hook(Box::new(|_| std::process::abort()));

    let (stop, stopped) = mpsc::channel();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(service) = service_control_handler::register(SERVICE_NAME, handler) else {
        return;
    };
    let report = |state, exit_code| {
        let accepts = match state {
            ServiceState::Running => ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            _ => ServiceControlAccept::empty(),
        };
        let _ = service.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accepts,
            exit_code: ServiceExitCode::Win32(exit_code),
            checkpoint: 0,
            wait_hint: Duration::ZERO,
            process_id: None,
        });
    };
    let engine = Arc::new(Engine::default());
    if let Err(e) = server::start(PIPE, true, engine.clone()) {
        return report(ServiceState::Stopped, e.raw_os_error().unwrap_or(1) as u32);
    }
    report(ServiceState::Running, 0);
    loop {
        ntfs::internal_drives()
            .iter()
            .for_each(|&letter| engine.add(letter));
        if !matches!(
            stopped.recv_timeout(NEW_DRIVES),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            break;
        }
    }
    report(ServiceState::Stopped, 0);
    // Nothing needs saving, and threads may be waiting for clients.
    std::process::exit(0);
}

fn run(letters: &[&str]) -> io::Result<()> {
    let letters: Vec<char> = letters
        .iter()
        .filter_map(|l| l.chars().next())
        .map(|l| l.to_ascii_uppercase())
        .collect();
    println!(
        "{}",
        trf!(
            "Internal drives: {:?}",
            "Eingebaute Laufwerke: {:?}",
            ntfs::internal_drives()
        )
    );
    let engine = Arc::new(Engine::start(&letters));
    server::start(TEST_PIPE, false, engine)?;
    println!(
        "{}",
        trf!(
            "Running for {letters:?}. Stop with Ctrl+C.",
            "Läuft für {letters:?}. Beenden mit Strg+C."
        )
    );
    loop {
        std::thread::park();
    }
}

fn connect(test: bool) -> io::Result<Client> {
    let client = if test {
        Client::connect_to_test()
    } else {
        Client::connect()
    };
    client.map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => io::Error::other(tr!(
            "The service is not running.",
            "Der Dienst läuft nicht."
        )),
        _ => e,
    })
}

fn status(mut client: Client) -> io::Result<()> {
    for drive in client.status()? {
        let state = match drive.state {
            State::Reading => tr!("being read", "wird eingelesen").into(),
            State::Ready => trf!(
                "ready, read in {} ms",
                "bereit, eingelesen in {} ms",
                drive.read_ms
            ),
            State::Failed(reason) => trf!("not readable: {reason}", "nicht lesbar: {reason}"),
        };
        println!(
            "{}: {:>9} {} {:>6.1} MB  {state}",
            drive.letter,
            drive.entries,
            tr!("entries", "Einträge"),
            drive.index_bytes as f64 / 1e6
        );
    }
    Ok(())
}

fn search(mut client: Client, query: &str) -> io::Result<()> {
    let started = Instant::now();
    let answer = client.search(query, 20)?;
    let elapsed = started.elapsed().as_secs_f64() * 1e3;
    for hit in &answer.hits {
        println!("{}{}", hit.path, if hit.is_dir { "\\" } else { "" });
    }
    println!(
        "{} {}{}{} in {elapsed:.1} ms",
        answer.hits.len(),
        tr!("results", "Treffer"),
        if answer.more {
            tr!(", there are more,", ", es gibt mehr,")
        } else {
            ""
        },
        if answer.reading {
            tr!(
                " (drives are still being read)",
                " (Laufwerke werden noch eingelesen)"
            )
        } else {
            ""
        }
    );
    Ok(())
}

fn sizes(mut client: Client, folder: &str) -> io::Result<()> {
    let started = Instant::now();
    let mut sizes = client.sizes(folder)?;
    let elapsed = started.elapsed().as_secs_f64() * 1e3;
    sizes
        .folders
        .sort_by_key(|(_, size)| std::cmp::Reverse(*size));
    for (name, size) in &sizes.folders {
        println!("{size:>16} {name}");
    }
    println!(
        "{}",
        trf!(
            "{} folders in {elapsed:.1} ms",
            "{} Ordner in {elapsed:.1} ms",
            sizes.folders.len()
        )
    );
    Ok(())
}

fn map(mut client: Client, folder: &str) -> io::Result<()> {
    let started = Instant::now();
    let map = client.map(folder)?;
    let elapsed = started.elapsed().as_secs_f64() * 1e3;
    for item in map.items.iter().filter(|item| !item.is_dir).take(30) {
        let mut path = item.name.clone();
        let mut parent = item.parent;
        while let Some(folder) = parent {
            let folder = &map.items[folder as usize];
            path = format!("{}\\{path}", folder.name);
            parent = folder.parent;
        }
        println!("{:>16} {path}", item.size);
    }
    println!(
        "{} {} {}, {elapsed:.1} ms",
        map.size,
        tr!(
            "bytes on disk, parts shown:",
            "Bytes belegt, gezeigte Teile:"
        ),
        map.items.len()
    );
    Ok(())
}

/// Times whole searches as the explorer would see them.
fn bench(mut client: Client) -> io::Result<()> {
    client.wait_until_read()?;
    println!(
        "{:<18} {:>8} {:>10} {:>10} {:>10}",
        tr!("search", "Suche"),
        tr!("results", "Treffer"),
        tr!("first", "erste"),
        tr!("median", "Median"),
        tr!("longest", "längste")
    );
    for query in [
        "e",
        "config",
        "readme.md",
        "ext:jpg;png",
        "ext:pdf",
        "type:folder src",
        "zzqqxxyy",
        "recent:",
        "size:>100mb",
        "date:week",
    ] {
        let mut times = Vec::new();
        let mut hits = 0;
        for _ in 0..30 {
            let started = Instant::now();
            hits = client.search(query, 200)?.hits.len();
            times.push(started.elapsed().as_secs_f64() * 1e3);
        }
        // The first one has to ask Windows about the folders.
        let first = times.remove(0);
        times.sort_by(f64::total_cmp);
        println!(
            "{query:<18} {hits:>8} {first:>7.1} ms {:>7.1} ms {:>7.1} ms",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
    Ok(())
}
