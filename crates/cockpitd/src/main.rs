//! Cockpit vNext host compute daemon (`cockpitd`).

use cockpit_ingress::{IngressError, IngressMode};

fn main() -> Result<(), IngressError> {
    let default_ingress = IngressMode::LoopbackOnly {
        control_port: 8766,
        preview_port: 8767,
    };
    default_ingress.validate()
}
