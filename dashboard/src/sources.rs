//! The places the window reads from. Each one answers on its own: when Docker is stopped or
//! the PC has no graphics card, that part stays empty and the rest goes on.

pub mod docker;
pub mod feed;
pub mod gpu;
pub mod holders;
pub mod ollama;
pub mod omp;
pub mod procs;
pub mod tern;
pub mod workers;
