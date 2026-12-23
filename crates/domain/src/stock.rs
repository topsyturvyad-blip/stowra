use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::{
    DeliveryLineId, Error, LocationId, MaterialId, OrderLineId, ReservationId, StockOwnerId, text,
};

/// What is standing on a location. Two pieces are the same stock only when all
/// of this is equal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, schemars::JsonSchema)]
pub struct Item {
    pub stock_owner_id: StockOwnerId,
    pub material_id: MaterialId,
    /// Pallet (handling unit) number.
    pub hu: Option<String>,
    pub batch: Option<String>,
    pub expiry: Option<NaiveDate>,
}

impl Item {
    /// Tidies typed text; blank pallet and batch numbers mean "none".
    pub fn new(
        stock_owner_id: StockOwnerId,
        material_id: MaterialId,
        hu: &str,
        batch: &str,
        expiry: Option<NaiveDate>,
    ) -> Result<Self, Error> {
        Ok(Self {
            stock_owner_id,
            material_id,
            hu: text::optional_upper("hu", hu)?,
            batch: text::optional_upper("batch", batch)?,
            expiry,
        })
    }
}

/// Pieces, always positive; the action says in which direction they go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Quantity(i64);

impl Quantity {
    pub fn new(pieces: i64) -> Result<Self, Error> {
        if (1..=1_000_000_000).contains(&pieces) {
            Ok(Self(pieces))
        } else {
            Err(Error::InvalidQuantity)
        }
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

/// One line of the append-only ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Movement {
    pub item: Item,
    pub quantity: Quantity,
    pub action: Action,
    /// Pallet to put the goods on; `None` leaves it to the owner's settings,
    /// see [`crate::StockOwnerSettings::arrive_on`].
    pub to_hu: Option<String>,
    /// The announced line that a receipt belongs to.
    pub delivery_line_id: Option<DeliveryLineId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Receipt {
        to: LocationId,
    },
    Move {
        from: LocationId,
        to: LocationId,
    },
    /// Taken for an order, e.g. from the rack to packing.
    Pick {
        from: LocationId,
        to: LocationId,
        reservation: ReservationId,
    },
    /// Like a pick, but for a whole wave; still to be split by order.
    Collect {
        from: LocationId,
        to: LocationId,
        reservation: ReservationId,
    },
    /// Collected goods are put with the rest of their order.
    Distribute {
        from: LocationId,
        to: LocationId,
        reservation: ReservationId,
    },
    /// Leaves the warehouse for an order.
    Issue {
        from: LocationId,
        reservation: ReservationId,
    },
    CorrectionUp {
        at: LocationId,
        reason: String,
    },
    CorrectionDown {
        at: LocationId,
        reason: String,
    },
}

impl Action {
    pub fn from(&self) -> Option<LocationId> {
        match *self {
            Self::Move { from, .. }
            | Self::Pick { from, .. }
            | Self::Collect { from, .. }
            | Self::Distribute { from, .. }
            | Self::Issue { from, .. } => Some(from),
            Self::CorrectionDown { at, .. } => Some(at),
            Self::Receipt { .. } | Self::CorrectionUp { .. } => None,
        }
    }

    pub fn to(&self) -> Option<LocationId> {
        match *self {
            Self::Receipt { to }
            | Self::Move { to, .. }
            | Self::Pick { to, .. }
            | Self::Collect { to, .. }
            | Self::Distribute { to, .. } => Some(to),
            Self::CorrectionUp { at, .. } => Some(at),
            Self::Issue { .. } | Self::CorrectionDown { .. } => None,
        }
    }
}

/// Part of a stock line promised to an order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub id: ReservationId,
    pub order_line_id: OrderLineId,
    pub quantity: i64,
}

/// The stock line a movement takes from: one item on one location.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StockLine {
    pub on_hand: i64,
    /// Oldest first.
    pub reservations: Vec<Reservation>,
}

impl StockLine {
    /// Pieces not promised to anybody.
    pub fn free(&self) -> i64 {
        self.on_hand - self.reservations.iter().map(|r| r.quantity).sum::<i64>()
    }

    pub fn check_reserve(&self, quantity: Quantity) -> Result<(), Error> {
        require(quantity.get(), self.free())
    }
}

fn require(requested: i64, available: i64) -> Result<(), Error> {
    if requested > available {
        return Err(Error::InsufficientStock {
            requested,
            available,
        });
    }
    Ok(())
}

impl Movement {
    pub fn new(item: Item, quantity: Quantity, action: Action) -> Result<Self, Error> {
        let clean = |field, value: String| text::required(field, &value);
        let action = match action {
            Action::CorrectionUp { at, reason } => Action::CorrectionUp {
                at,
                reason: clean("reason", reason)?,
            },
            Action::CorrectionDown { at, reason } => Action::CorrectionDown {
                at,
                reason: clean("reason", reason)?,
            },
            other => other,
        };
        Ok(Self {
            item,
            quantity,
            action,
            to_hu: None,
            delivery_line_id: None,
        })
    }

    /// Puts the goods on this pallet; blank changes nothing.
    pub fn onto(mut self, hu: &str) -> Result<Self, Error> {
        self.to_hu = text::optional_upper("to_hu", hu)?;
        Ok(self)
    }

    /// Checks that the goods go anywhere and that `source` can give the goods, and returns how much of each
    /// reservation leaves it: carried along to the destination, or fulfilled
    /// when the goods are issued.
    ///
    /// - A move takes free pieces first; when they run out, the oldest
    ///   reservations go with the goods.
    /// - A pick or issue takes exactly the pieces of its reservation.
    /// - A correction down never takes promised pieces.
    pub fn leave(&self, source: &StockLine) -> Result<Vec<(ReservationId, i64)>, Error> {
        let (from, to) = (self.action.from(), self.action.to());
        let same_pallet = self.to_hu.is_none() || self.to_hu == self.item.hu;
        if from.is_some() && from == to && same_pallet {
            return Err(Error::SameLocation);
        }
        let quantity = self.quantity.get();
        let free = source.free();
        match &self.action {
            Action::Receipt { .. } | Action::CorrectionUp { .. } => Ok(vec![]),
            Action::CorrectionDown { .. } => require(quantity, free).map(|()| vec![]),
            Action::Move { .. } => {
                require(quantity, source.on_hand)?;
                let mut promised = quantity - free;
                let mut shares = vec![];
                for r in &source.reservations {
                    if promised > 0 {
                        let share = promised.min(r.quantity);
                        promised -= share;
                        shares.push((r.id, share));
                    }
                }
                Ok(shares)
            }
            Action::Pick { reservation, .. }
            | Action::Collect { reservation, .. }
            | Action::Distribute { reservation, .. }
            | Action::Issue { reservation, .. } => {
                let own = source.reservations.iter().find(|r| r.id == *reservation);
                require(quantity, own.map_or(0, |r| r.quantity))?;
                Ok(vec![(*reservation, quantity)])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movement(quantity: i64, action: Action) -> Movement {
        let item = Item::new(StockOwnerId::new(), MaterialId::new(), "", "", None).unwrap();
        Movement::new(item, Quantity::new(quantity).unwrap(), action).unwrap()
    }

    fn line(on_hand: i64, reserved: &[i64]) -> StockLine {
        StockLine {
            on_hand,
            reservations: reserved
                .iter()
                .map(|&quantity| Reservation {
                    id: ReservationId::new(),
                    order_line_id: OrderLineId::new(),
                    quantity,
                })
                .collect(),
        }
    }

    fn relocation() -> Action {
        Action::Move {
            from: LocationId::new(),
            to: LocationId::new(),
        }
    }

    fn short(requested: i64, available: i64) -> Result<Vec<(ReservationId, i64)>, Error> {
        Err(Error::InsufficientStock {
            requested,
            available,
        })
    }

    #[test]
    fn stock_never_goes_negative() {
        let at = LocationId::new();
        let actions = [
            relocation(),
            Action::CorrectionDown {
                at,
                reason: "damaged".into(),
            },
        ];
        for action in actions {
            assert_eq!(movement(5, action.clone()).leave(&line(5, &[])), Ok(vec![]));
            assert_eq!(movement(6, action).leave(&line(5, &[])), short(6, 5));
        }
    }

    #[test]
    fn reservations_follow_a_move() {
        let source = line(10, &[3, 4]);
        let [first, second] = [source.reservations[0].id, source.reservations[1].id];
        let carried = |quantity| movement(quantity, relocation()).leave(&source);
        // 3 free pieces go first, then the oldest reservation.
        assert_eq!(carried(3), Ok(vec![]));
        assert_eq!(carried(5), Ok(vec![(first, 2)]));
        assert_eq!(carried(7), Ok(vec![(first, 3), (second, 1)]));
        assert_eq!(carried(10), Ok(vec![(first, 3), (second, 4)]));
        assert_eq!(carried(11), short(11, 10));
    }

    #[test]
    fn pick_and_issue_take_only_their_own_reservation() {
        let source = line(10, &[3, 4]);
        let own = source.reservations[1].id;
        for (reservation, available) in [(own, 4), (ReservationId::new(), 0)] {
            let from = LocationId::new();
            let actions = [
                Action::Issue { from, reservation },
                Action::Pick {
                    from,
                    to: LocationId::new(),
                    reservation,
                },
            ];
            for action in actions {
                let leave = |quantity| movement(quantity, action.clone()).leave(&source);
                assert_eq!(leave(5), short(5, available));
                if available > 0 {
                    assert_eq!(leave(4), Ok(vec![(own, 4)]));
                }
            }
        }
    }

    #[test]
    fn promised_pieces_cannot_be_reserved_again_or_corrected_away() {
        let source = line(10, &[8]);
        let quantity = |q| Quantity::new(q).unwrap();
        assert!(source.check_reserve(quantity(2)).is_ok());
        assert!(source.check_reserve(quantity(3)).is_err());
        let down = Action::CorrectionDown {
            at: LocationId::new(),
            reason: "count".into(),
        };
        assert_eq!(movement(3, down).leave(&source), short(3, 2));
    }

    #[test]
    fn nonsense_movements_are_refused() {
        let item = Item::new(StockOwnerId::new(), MaterialId::new(), "", "", None).unwrap();
        let at = LocationId::new();
        let new = |action| Movement::new(item.clone(), Quantity(1), action);
        assert_eq!(
            new(Action::Move { from: at, to: at }).and_then(|m| m.leave(&line(5, &[])).map(|_| m)),
            Err(Error::SameLocation)
        );
        assert_eq!(
            new(Action::CorrectionUp {
                at,
                reason: "  ".into()
            }),
            Err(Error::Required { field: "reason" })
        );
        for bad in [0, -1, i64::MAX] {
            assert_eq!(Quantity::new(bad), Err(Error::InvalidQuantity));
        }
    }
}
