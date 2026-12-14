//! Cockpit vNext host compute daemon (`cockpitd`).

use cockpit_ingress::{IngressError, IngressMode};

fn main() -> Result<(), IngressError> {
    let _default_ingress = IngressMode::loopback(8766, 8767)?;
    Ok(())
}
