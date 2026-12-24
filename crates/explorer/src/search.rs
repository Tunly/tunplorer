//! Asks the index service.

use std::io::{self, ErrorKind};
use std::sync::{Arc, Mutex};

use gpui_kit::Global;
use index_service::client::Client;
use index_service::protocol::{Hits, Map, Sizes};

/// More than anyone reads, and quick to show.
const LIMIT: u16 = 200;

/// Hits, or what to tell the user.
pub type Answer = Result<Hits, String>;

/// Answers queries. Blocks, so not for the UI thread. Tests put in their own.
#[derive(Clone)]
pub struct Source(Arc<dyn Fn(&str) -> Answer + Send + Sync>);

impl Global for Source {}

impl Source {
    pub fn new(answer: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Self {
        Self(Arc::new(answer))
    }

    /// The installed service. The connection stays open between queries.
    pub fn service() -> Self {
        let connection = Mutex::new(None);
        Self::new(move |query| {
            let mut connection = connection.lock().unwrap_or_else(|e| e.into_inner());
            let search = |client: &mut Client| client.search(query, LIMIT);
            ask(&mut connection, search).map_err(|e| explain(&e).into())
        })
    }

    pub fn ask(&self, query: &str) -> Answer {
        self.0(query)
    }
}

/// Tells the sizes of the folders in a folder. `None` without a service that
/// knows them. Blocks as well.
#[derive(Clone)]
pub struct SizeSource(Arc<TellSizes>);

type TellSizes = dyn Fn(&str) -> Option<Sizes> + Send + Sync;

impl Global for SizeSource {}

impl SizeSource {
    pub fn new(answer: impl Fn(&str) -> Option<Sizes> + Send + Sync + 'static) -> Self {
        Self(Arc::new(answer))
    }

    /// Has a connection of its own, so that searches never wait for sizes.
    pub fn service() -> Self {
        let connection = Mutex::new(None);
        Self::new(move |folder| {
            let mut connection = connection.lock().unwrap_or_else(|e| e.into_inner());
            ask(&mut connection, |client| client.sizes(folder)).ok()
        })
    }

    pub fn ask(&self, folder: &str) -> Option<Sizes> {
        self.0(folder)
    }
}

/// Tells what takes the most room in a folder, or what to tell the user.
/// Blocks as well.
#[derive(Clone)]
pub struct MapSource(Arc<TellMap>);

type TellMap = dyn Fn(&str) -> Result<Map, String> + Send + Sync;

impl Global for MapSource {}

impl MapSource {
    pub fn new(answer: impl Fn(&str) -> Result<Map, String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(answer))
    }

    /// With a connection of its own as well, as large maps take a moment.
    pub fn service() -> Self {
        let connection = Mutex::new(None);
        Self::new(move |folder| {
            let mut connection = connection.lock().unwrap_or_else(|e| e.into_inner());
            ask(&mut connection, |client| client.map(folder)).map_err(|e| match e.kind() {
                ErrorKind::NotFound => tr!(
                    "The search service is not running. There is no map without it.",
                    "Der Suchdienst läuft nicht. Ohne ihn gibt es keine Karte."
                )
                .into(),
                _ => explain(&e).into(),
            })
        })
    }

    pub fn ask(&self, folder: &str) -> Result<Map, String> {
        self.0(folder)
    }
}

fn ask<T>(
    connection: &mut Option<Client>,
    question: impl Fn(&mut Client) -> io::Result<T>,
) -> io::Result<T> {
    if let Some(mut client) = connection.take() {
        match question(&mut client) {
            // The service may have been restarted since the last question.
            Err(e) if e.kind() != ErrorKind::InvalidInput => {}
            answer => {
                *connection = Some(client);
                return answer;
            }
        }
    }
    let mut client = connect()?;
    let answer = question(&mut client);
    let usable = match &answer {
        Ok(_) => true,
        Err(e) => e.kind() == ErrorKind::InvalidInput,
    };
    *connection = usable.then_some(client);
    answer
}

fn connect() -> io::Result<Client> {
    // For testing against a service that runs as a normal program.
    if std::env::var_os("EXPLORER_TEST_SERVICE").is_some() {
        Client::connect_to_test()
    } else {
        Client::connect()
    }
}

fn explain(error: &io::Error) -> &'static str {
    match error.kind() {
        ErrorKind::NotFound => tr!(
            "The search service is not running. There is no search without it.",
            "Der Suchdienst läuft nicht. Ohne ihn gibt es keine Suche."
        ),
        ErrorKind::InvalidInput => {
            tr!(
                "The filter is incomplete or unknown. Examples: type:folder, size:>100mb, date:week, date:2026-12.",
                "Der Filter ist unvollständig oder unbekannt. Beispiele: type:folder, size:>100mb, date:week, date:2026-12."
            )
        }
        ErrorKind::PermissionDenied => {
            tr!(
                "Another program answers in place of the search service. To be safe, nothing is searched.",
                "Statt des Suchdienstes antwortet ein anderes Programm. Zur Sicherheit wird nicht gesucht."
            )
        }
        _ => tr!(
            "The search service does not answer. Its version may not match Tunplorer.",
            "Der Suchdienst antwortet nicht. Vielleicht passt seine Version nicht zu Tunplorer."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::Source;
    use crate::files::Listing;
    use std::time::Instant;

    /// From the question to rows that can be drawn.
    #[test]
    #[ignore = "needs EXPLORER_TEST_SERVICE and a service started with `tunplorer-service run`"]
    fn real_search() {
        let source = Source::service();
        while source.ask("").unwrap().reading {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(source.ask("type:x").unwrap_err().contains("type:"));
        for query in ["e", "config", "ext:jpg;png", "type:folder src", "recent:"] {
            let mut times: Vec<_> = (0..30)
                .map(|_| {
                    let started = Instant::now();
                    let hits = source.ask(query).unwrap().hits;
                    assert!(!Listing::of_hits(hits).entries.is_empty());
                    started.elapsed()
                })
                .collect();
            let first = times.remove(0);
            times.sort();
            println!(
                "{query}: first {first:?}, median {:?}, longest {:?}",
                times[14], times[28]
            );
        }
    }
}
