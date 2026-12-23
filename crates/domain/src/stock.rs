use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::{Error, LocationId, MaterialId, ReservationId, StockOwnerId, text};

/// What is standing on a location. Two pieces are the same stock only when all
/// of this is equal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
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
        let upper = |s: Option<String>| s.map(|s| s.to_uppercase());
        Ok(Self {
            stock_owner_id,
            material_id,
            hu: upper(text::optional("hu", hu)?),
            batch: upper(text::optional("batch", batch)?),
            expiry,
        })
    }
}

/// Pieces, always positive; the action says in which direction they go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Movement {
    pub item: Item,
    pub quantity: Quantity,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
        order_ref: String,
    },
    /// Leaves the warehouse for an order.
    Issue {
        from: LocationId,
        order_ref: String,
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
            Self::Move { from, .. } | Self::Pick { from, .. } | Self::Issue { from, .. } => {
                Some(from)
            }
            Self::CorrectionDown { at, .. } => Some(at),
            Self::Receipt { .. } | Self::CorrectionUp { .. } => None,
        }
    }

    pub fn to(&self) -> Option<LocationId> {
        match *self {
            Self::Receipt { to } | Self::Move { to, .. } | Self::Pick { to, .. } => Some(to),
            Self::CorrectionUp { at, .. } => Some(at),
            Self::Issue { .. } | Self::CorrectionDown { .. } => None,
        }
    }
}

/// Part of a stock line promised to an order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub id: ReservationId,
    pub order_ref: String,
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
        if action.from().is_some() && action.from() == action.to() {
            return Err(Error::SameLocation);
        }
        let clean = |field, value: String| text::required(field, &value);
        let action = match action {
            Action::Pick {
                from,
                to,
                order_ref,
            } => Action::Pick {
                from,
                to,
                order_ref: clean("order_ref", order_ref)?,
            },
            Action::Issue { from, order_ref } => Action::Issue {
                from,
                order_ref: clean("order_ref", order_ref)?,
            },
            Action::CorrectionUp { at, reason } => Action::CorrectionUp {
                at,
                reason: clean("reason", reason)?,
            },
            Action::CorrectionDown { at, reason } => Action::CorrectionDown {
                at,
                reason: clean("reason", reason)?,
            },
            other @ (Action::Receipt { .. } | Action::Move { .. }) => other,
        };
        Ok(Self {
            item,
            quantity,
            action,
        })
    }

    /// Checks that `source` can give the goods, and returns how much of each
    /// reservation leaves it: carried along to the destination, or fulfilled
    /// when the goods are issued.
    ///
    /// - A move takes free pieces first; when they run out, the oldest
    ///   reservations go with the goods.
    /// - A pick or issue uses its own order's reservations first, then free
    ///   pieces, never what is promised to another order.
    /// - A correction down never takes promised pieces.
    pub fn leave(&self, source: &StockLine) -> Result<Vec<(ReservationId, i64)>, Error> {
        let quantity = self.quantity.get();
        let free = source.free();
        let shares = |order: Option<&str>, mut wanted: i64| {
            let mut shares = vec![];
            for r in &source.reservations {
                if order.is_none_or(|o| o == r.order_ref) && wanted > 0 {
                    let share = wanted.min(r.quantity);
                    wanted -= share;
                    shares.push((r.id, share));
                }
            }
            shares
        };
        match &self.action {
            Action::Receipt { .. } | Action::CorrectionUp { .. } => Ok(vec![]),
            Action::CorrectionDown { .. } => require(quantity, free).map(|()| vec![]),
            Action::Move { .. } => {
                require(quantity, source.on_hand)?;
                Ok(shares(None, quantity - free))
            }
            Action::Pick { order_ref, .. } | Action::Issue { order_ref, .. } => {
                let own = shares(Some(order_ref), quantity);
                let promised: i64 = own.iter().map(|(_, share)| share).sum();
                require(quantity, promised + free)?;
                Ok(own)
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

    fn line(on_hand: i64, reserved: &[(&str, i64)]) -> StockLine {
        StockLine {
            on_hand,
            reservations: reserved
                .iter()
                .map(|&(order_ref, quantity)| Reservation {
                    id: ReservationId::new(),
                    order_ref: order_ref.into(),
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

    fn issue(order_ref: &str) -> Action {
        Action::Issue {
            from: LocationId::new(),
            order_ref: order_ref.into(),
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
            issue("SO-1"),
            Action::Pick {
                from: at,
                to: LocationId::new(),
                order_ref: "SO-1".into(),
            },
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
        let source = line(10, &[("SO-1", 3), ("SO-2", 4)]);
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
    fn issue_takes_own_reservation_then_free_never_another_orders() {
        let source = line(10, &[("SO-1", 3), ("SO-2", 4)]);
        let second = source.reservations[1].id;
        let leave = |quantity, order| movement(quantity, issue(order)).leave(&source);
        assert_eq!(leave(2, "SO-2"), Ok(vec![(second, 2)]));
        assert_eq!(leave(7, "SO-2"), Ok(vec![(second, 4)]));
        assert_eq!(leave(8, "SO-2"), short(8, 7));
        assert_eq!(leave(4, "SO-3"), short(4, 3));
    }

    #[test]
    fn promised_pieces_cannot_be_reserved_again_or_corrected_away() {
        let source = line(10, &[("SO-1", 8)]);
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
            new(Action::Move { from: at, to: at }),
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
