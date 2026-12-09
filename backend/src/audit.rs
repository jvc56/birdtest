//! Append-only record of every significant action, for debugging and
//! accountability. Writes are best-effort in the sense that they share the
//! caller's transaction — an audit failure rolls back the action it describes.

use crate::error::AppResult;
use sqlx::PgConnection;
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
pub async fn log(
    conn: &mut PgConnection,
    action: &str,
    actor_user_id: Option<Uuid>,
    actor_anon_uuid: Option<Uuid>,
    target_type: Option<&str>,
    target_id: Option<String>,
    job_id: Option<Uuid>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log
             (action, actor_user_id, actor_anon_uuid, target_type, target_id, job_id)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(action)
    .bind(actor_user_id)
    .bind(actor_anon_uuid)
    .bind(target_type)
    .bind(target_id)
    .bind(job_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// An account's own action on its credentials: an API key issued, suspended,
/// resumed or revoked, a password reset, an address confirmed. The account is
/// both actor and, for the password and address, target. A key's label is not
/// recorded: it is the owner's free text, and the log is append-only, so it
/// would outlive the account's deletion.
///
/// These are what a takeover leaves behind -- keys minted, then revoked by the
/// owner; a password reset -- and a revoked key's row is deleted, so this row is
/// the only record it existed. They are also what a restore to an earlier point
/// silently undoes, and what RUNBOOK §1 re-applies from (the audit's pass 22).
pub async fn log_account(
    conn: &mut PgConnection,
    action: &str,
    user_id: Uuid,
    target_type: &str,
    target_id: String,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log (action, actor_user_id, target_type, target_id)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(action)
    .bind(user_id)
    .bind(target_type)
    .bind(target_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// A job the server completed itself -- its stopping rule, its match test, its last
/// generation -- with the verdict in `reason` when there is one. Only the admin
/// path logged `job.completed`, and `jobs` keeps no completion time, so nothing
/// said when such a job finished (the audit's pass 22). No actor: the server.
pub async fn log_server_completion(
    conn: &mut PgConnection,
    job_id: Uuid,
    reason: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log (action, target_type, target_id, job_id, old_status, new_status, reason)
         VALUES ('job.completed', 'job', $1, $2, 'active', 'completed', $3)",
    )
    .bind(job_id.to_string())
    .bind(job_id)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// A step the server took on a job by itself, with what it did in `reason`:
/// an archive's switch to serving, its finish, or its failure (`archive`),
/// which run on a background task long after the admin who started it. No
/// actor: the server.
pub async fn log_server_detail(
    conn: &mut PgConnection,
    action: &str,
    job_id: Uuid,
    reason: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log (action, target_type, target_id, job_id, reason)
         VALUES ($1, 'job', $2, $3, $4)",
    )
    .bind(action)
    .bind(job_id.to_string())
    .bind(job_id)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// A job the server switched off itself: its tasks kept hitting the time limit
/// (`routes::worker::record_time_limit`). `job.set_aside`, from active to
/// inactive, with the allocation it moved from and why in `reason`. No actor:
/// the server.
pub async fn log_server_set_aside(conn: &mut PgConnection, job_id: Uuid, reason: &str) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log (action, target_type, target_id, job_id, old_status, new_status, reason)
         VALUES ('job.set_aside', 'job', $1, $2, 'active', 'inactive', $3)",
    )
    .bind(job_id.to_string())
    .bind(job_id)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// Status transitions carry the old and new value so the log reads as a history,
/// and an activation or deactivation the allocation it moved between in
/// `reason` ("0% -> 40%"): the allocation is what switches a job on and off.
pub async fn log_status_change(
    conn: &mut PgConnection,
    action: &str,
    actor_user_id: Uuid,
    job_id: Uuid,
    old_status: &str,
    new_status: &str,
    reason: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log
             (action, actor_user_id, target_type, target_id, job_id, old_status, new_status, reason)
         VALUES ($1, $2, 'job', $3, $4, $5, $6, $7)",
    )
    .bind(action)
    .bind(actor_user_id)
    .bind(job_id.to_string())
    .bind(job_id)
    .bind(old_status)
    .bind(new_status)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn log_ban(
    conn: &mut PgConnection,
    actor_user_id: Uuid,
    target_id: String,
    reason: Option<String>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log (action, actor_user_id, target_type, target_id, reason)
         VALUES ('worker.banned', $1, 'worker', $2, $3)",
    )
    .bind(actor_user_id)
    .bind(target_id)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// An action logged with free-text detail in `reason`.
///
/// Its reason for existing is the destructive endpoints: each writes a census
/// of what it is about to destroy, *before* destroying it and in the same
/// transaction, so the row exists whether or not the delete succeeds and
/// describes state that by the time anyone reads it is gone. That census is
/// what makes a selective restore tractable (PLAN.md, "Making backups visible" and "Restore") —
/// the first question after a mistaken purge is what was lost, and the
/// database no longer contains the answer.
pub async fn log_detail(
    conn: &mut PgConnection,
    action: &str,
    actor_user_id: Uuid,
    target_type: &str,
    target_id: String,
    job_id: Option<Uuid>,
    census: String,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log
             (action, actor_user_id, target_type, target_id, job_id, reason)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(action)
    .bind(actor_user_id)
    .bind(target_type)
    .bind(target_id)
    .bind(job_id)
    .bind(census)
    .execute(conn)
    .await?;
    Ok(())
}

/// A worker action logged with free-text detail in `reason`.
///
/// [`log_detail`] carries a reason but insists on an admin actor; a worker is
/// a user *or* an anonymous UUID, and may be neither an admin nor a user at
/// all. Declining is the case that needs it: the reason a claim came back is
/// the only record that a worker declined rather than simply stopped, and it
/// is what turns "are clients failing tasks locally?" into a query.
#[allow(clippy::too_many_arguments)]
pub async fn log_worker_detail(
    conn: &mut PgConnection,
    action: &str,
    actor_user_id: Option<Uuid>,
    actor_anon_uuid: Option<Uuid>,
    target_type: &str,
    target_id: String,
    job_id: Option<Uuid>,
    reason: String,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_log
             (action, actor_user_id, actor_anon_uuid, target_type, target_id, job_id, reason)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(action)
    .bind(actor_user_id)
    .bind(actor_anon_uuid)
    .bind(target_type)
    .bind(target_id)
    .bind(job_id)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}
