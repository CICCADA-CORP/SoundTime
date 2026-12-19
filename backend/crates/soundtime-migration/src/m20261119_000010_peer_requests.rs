use sea_orm_migration::prelude::*;

/// Remember incoming catalogue-access requests independently from a total ban.
/// A rejected request remains reachable but cannot export the local catalogue.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE federation_peer_policies
                     ADD COLUMN requested_at timestamptz,
                     ADD COLUMN request_state text
                         CHECK (request_state IN ('pending','approved','rejected'));
                 CREATE INDEX federation_pending_peer_requests
                     ON federation_peer_policies(requested_at)
                     WHERE request_state='pending'",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP INDEX federation_pending_peer_requests;
                 ALTER TABLE federation_peer_policies
                     DROP COLUMN requested_at,
                     DROP COLUMN request_state",
            )
            .await?;
        Ok(())
    }
}
