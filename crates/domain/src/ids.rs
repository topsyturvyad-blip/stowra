use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! ids {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            /// A new time-ordered (UUID v7) id.
            #[allow(clippy::new_without_default)]
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }
        }
    )+};
}

ids!(
    OrganizationId,
    WarehouseId,
    LocationId,
    StockOwnerId,
    MaterialId,
    MovementId,
    ReservationId,
    OrderId,
    OrderLineId,
    DeliveryId,
    DeliveryLineId,
    WaveId,
    CountId,
);
