//! Dialing a fabric's hub (CONTRACTS §5.2, §5.5; bead f22): pick the driver
//! for the fabric's link kind, build the `DialTarget`, start the session.

use mmux_link::{DialTarget, LinkConn, LinkDriver, LinkError};

/// One planned link of this daemon: which fabric, over which driver, to where.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkPlan {
    pub fabric: String,
    /// `ws` | a `[[driver]]` / `[[link]]` name (`relay-mac` fabrics are never dialed).
    pub link: String,
    pub target: DialTarget,
}

/// Open one raw link with `driver` (no session layer yet).
pub async fn dial(driver: &dyn LinkDriver, plan: &LinkPlan) -> Result<LinkConn, LinkError> {
    // stub: f22 (SessionClient::start with the machine-key signer, redial, resume)
    driver.dial(&plan.target).await
}
