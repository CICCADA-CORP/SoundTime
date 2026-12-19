use sea_orm_migration::prelude::*;

/// Persist the remote catalogue mode learned during presence negotiation.
/// NULL is meaningful: older peers do not advertise whether approval is required.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE p2p_peers ADD COLUMN explicit_catalog boolean")
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE p2p_peers DROP COLUMN explicit_catalog")
            .await?;
        Ok(())
    }
}
