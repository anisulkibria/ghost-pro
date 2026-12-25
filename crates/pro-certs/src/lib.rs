//! `pro-certs` — the certificates the edge serves with.
//!
//! One certificate per hostname. The platform used to ask for a single
//! certificate naming every site it held, which capped it at a hundred
//! addresses, let one customer's broken DNS block everybody's renewal, and
//! took HTTPS away from every site each time one was added, because the new
//! list matched no certificate already on disk.
//!
//! * [`store`] answers each connection with the right certificate.
//! * [`acme`] gets one from Let's Encrypt, for one name.
//! * [`pem`] reads and checks a certificate, including one a customer bought.
//!
//! Deciding *which* names need one, and remembering them, is
//! `pro_web::certificates`.
pub mod acme;
pub mod pem;
pub mod store;

pub use pem::Info;
pub use store::CertStore;
