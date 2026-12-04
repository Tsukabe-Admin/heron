//! The places the window reads from. Each one answers on its own: when Docker is stopped or
//! the PC has no graphics card, that part stays empty and the rest goes on.

pub mod antigravity;
pub mod asks;
pub mod claude;
pub mod docker;
pub mod feed;
pub mod gpu;
pub mod holders;
pub mod http;
pub mod llama_server;
pub mod llama_swap;
pub mod lm_studio;
pub mod ollama;
pub mod omp;
pub mod procs;
pub mod runtimes;
pub mod tern;
pub mod vllm;
pub mod workers;
