//! Lets PostgreSQL clients talk to a Quarry database. Each has a thread and a
//! connection of its own, and since readers never wait in Quarry, neither do
//! the clients.
//!
//! There are no passwords and there is no encryption, so this is for programs
//! on the same machine.

mod copy;
mod courtesy;
mod session;
mod types;
mod wire;

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use quarry::Database;

use session::Session;
use wire::{Fields, Out, invalid, read_startup};

const PROTOCOL: i32 = 3 << 16;
const CANCEL: i32 = (1234 << 16) + 5678;
const TLS: i32 = (1234 << 16) + 5679;
const KERBEROS: i32 = (1234 << 16) + 5680;
/// Each client costs a thread.
const MOST_CLIENTS: usize = 200;

/// Who may stop the query of which client.
#[derive(Default)]
struct Clients {
    last: i32,
    /// By number: a secret, and the switch that stops the query.
    open: HashMap<i32, (i32, Arc<AtomicBool>)>,
}

#[derive(Clone)]
pub struct Server {
    database: Database,
    clients: Arc<Mutex<Clients>>,
}

impl Server {
    pub fn new(database: Database) -> Self {
        Self { database, clients: Arc::default() }
    }

    /// Starts to listen. Gives the address, whose port may have been chosen by
    /// the system, and what to call to serve clients for ever.
    pub fn listen(
        self,
        address: &[SocketAddr],
    ) -> io::Result<(SocketAddr, impl FnOnce() + Send + use<>)> {
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        let serve = move || {
            for stream in listener.incoming().flatten() {
                let server = self.clone();
                // A client that breaks the rules loses its connection, and that
                // is all there is to say about it.
                thread::spawn(move || drop(server.welcome(stream)));
            }
        };
        Ok((address, serve))
    }

    fn clients(&self) -> MutexGuard<'_, Clients> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn welcome(&self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        let mut input = BufReader::new(stream.try_clone()?);
        let mut output = stream;
        loop {
            let message = read_startup(&mut input)?;
            let mut fields = Fields(&message);
            match fields.i32()? {
                // The client then asks again without it, or gives up.
                TLS | KERBEROS => output.write_all(b"N")?,
                CANCEL => {
                    let (number, secret) = (fields.i32()?, fields.i32()?);
                    if let Some((own, switch)) = self.clients().open.get(&number)
                        && *own == secret
                    {
                        switch.store(true, Ordering::Relaxed);
                    }
                    return Ok(());
                }
                version if version >> 16 == PROTOCOL >> 16 => {
                    break;
                }
                _ => return Err(invalid("this version of the protocol is not known")),
            }
        }

        let connection = self.database.connect();
        let switch = connection.interrupt.clone();
        let secret = RandomState::new().hash_one(0) as i32;
        let number = {
            let mut clients = self.clients();
            if clients.open.len() >= MOST_CLIENTS {
                let mut out = Out::default();
                session::write_error(&mut out, "FATAL", "53300", "there are too many clients");
                drop(clients);
                return output.write_all(&out.0);
            }
            clients.last = clients.last.wrapping_add(1);
            let number = clients.last;
            clients.open.insert(number, (secret, switch));
            number
        };
        let result = Session::new(connection).serve(&mut input, &mut output, (number, secret));
        self.clients().open.remove(&number);
        result
    }
}
