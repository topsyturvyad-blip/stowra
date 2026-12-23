use serde::Serialize;

use crate::{
    Error, LocationId, MaterialId, OrganizationId, StockOwnerId, StockOwnerSettings, WarehouseId,
    WarehouseSettings, text,
};

pub fn clean_name(name: &str) -> Result<String, Error> {
    text::required("name", name)
}

/// The tenant. Everything else belongs to exactly one organization.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Organization {
    pub id: OrganizationId,
    pub name: String,
}

impl Organization {
    pub fn new(name: &str) -> Result<Self, Error> {
        Ok(Self {
            id: OrganizationId::new(),
            name: text::required("name", name)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Warehouse {
    pub id: WarehouseId,
    pub organization_id: OrganizationId,
    pub name: String,
    pub settings: WarehouseSettings,
}

impl Warehouse {
    pub fn new(
        organization_id: OrganizationId,
        name: &str,
        settings: WarehouseSettings,
    ) -> Result<Self, Error> {
        settings.validate()?;
        Ok(Self {
            id: WarehouseId::new(),
            organization_id,
            name: text::required("name", name)?,
            settings,
        })
    }
}

/// A place in a warehouse. Its kind and parts follow from the code and the
/// warehouse settings, see [`WarehouseSettings::resolve`].
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Location {
    pub id: LocationId,
    pub organization_id: OrganizationId,
    pub warehouse_id: WarehouseId,
    pub code: String,
}

impl Location {
    pub fn new(warehouse: &Warehouse, code: &str) -> Result<Self, Error> {
        Ok(Self {
            id: LocationId::new(),
            organization_id: warehouse.organization_id,
            warehouse_id: warehouse.id,
            code: warehouse.settings.resolve(code)?.code,
        })
    }
}

/// Whose goods they are: a 3PL client, or the shop itself. Belongs to the
/// organization, so one owner can keep stock in several of its warehouses.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct StockOwner {
    pub id: StockOwnerId,
    pub organization_id: OrganizationId,
    pub name: String,
    pub settings: StockOwnerSettings,
}

impl StockOwner {
    pub fn new(
        organization_id: OrganizationId,
        name: &str,
        settings: StockOwnerSettings,
    ) -> Result<Self, Error> {
        settings.validate()?;
        Ok(Self {
            id: StockOwnerId::new(),
            organization_id,
            name: text::required("name", name)?,
            settings,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Material {
    pub id: MaterialId,
    pub organization_id: OrganizationId,
    pub stock_owner_id: StockOwnerId,
    pub code: String,
    pub name: String,
}

impl Material {
    pub fn new(owner: &StockOwner, code: &str, name: &str) -> Result<Self, Error> {
        Ok(Self {
            id: MaterialId::new(),
            organization_id: owner.organization_id,
            stock_owner_id: owner.id,
            code: owner.settings.material_code.normalize(code)?,
            name: text::required("name", name)?,
        })
    }
}
