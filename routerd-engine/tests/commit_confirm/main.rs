//! Commit-confirm on a simulated device, with faults at every step.

#[path = "../engine/support.rs"]
#[allow(dead_code)]
mod base;

mod approval;
mod crash;
mod guard;
mod lifecycle;
mod model;
mod network_step;
mod read_errors;
mod reset;
mod storage;
mod support;
mod taint;
mod validation;
