variable "project" {
  description = "Name prefix applied to every resource."
  type        = string
  default     = "birdtest"
}

variable "name_suffix" {
  description = <<-EOT
    Appended to the resource-name prefix. Empty for the one production stack.
    A region-loss rebuild (RUNBOOK.md §5) applies a second copy of this stack
    into the same account, where every bucket name (global) and IAM role name
    (account-wide) of the first is still taken -- the lost region's buckets
    and the DR replicas alike -- so it sets one, such as "-dr".
  EOT
  type        = string
  default     = ""

  validation {
    condition     = can(regex("^(-[a-z0-9]+)?$", var.name_suffix))
    error_message = "name_suffix is empty or a hyphen followed by lowercase letters and digits, such as \"-dr\"."
  }

  # The one suffix that rebuilds a production name: "-backup" makes the copy's
  # web task role birdtest-backup-task, production's backup role, and the
  # apply fails half-way (checked against every name the stack builds).
  validation {
    condition     = var.name_suffix != "-backup"
    error_message = "name_suffix must not be \"-backup\": the copy's task role would be production's birdtest-backup-task. Use one such as \"-dr\"."
  }
}

variable "region" {
  description = "AWS region to deploy into."
  type        = string
  default     = "us-east-1"

  validation {
    # An empty one is not refused by the provider: it falls back to the
    # CLI's region, which during RUNBOOK §5 is likely the one that was lost.
    condition     = can(regex("^[a-z]{2}(-[a-z]+)+-[0-9]+$", var.region))
    error_message = "region must be an AWS region name, such as us-east-1."
  }
}

variable "vpc_cidr" {
  type    = string
  default = "10.20.0.0/16"
}

variable "azs" {
  description = <<-EOT
    Availability zones, at least two (the ALB and the RDS subnet group both need
    two). Unset, the region's first two zones that need no opt-in: the old
    default named us-east-1's, so a stack in any other region that set
    `region` without `azs` failed at its first subnet -- as did RUNBOOK §5's
    "<region>a" and "<region>b" in a region whose accounts get other letters.
  EOT
  type        = list(string)
  default     = null

  validation {
    condition     = var.azs == null || length(coalesce(var.azs, [])) >= 2
    error_message = "azs needs at least two availability zones."
  }
}

variable "backend_image" {
  description = "ECR image the backend's service runs (the Axum backend), at the tag of the commit that last changed it."
  type        = string

  validation {
    condition     = length(trimspace(var.backend_image)) > 0
    error_message = "backend_image is the image built with --target backend."
  }
}

variable "frontend_image" {
  description = "ECR image the frontend's service runs (Nginx serving the SvelteKit build). Its own tag: a release that changes only the backend leaves it as it is, and the reverse."
  type        = string

  validation {
    condition     = length(trimspace(var.frontend_image)) > 0
    error_message = "frontend_image is the image built from frontend/."
  }
}

variable "db_instance_class" {
  type    = string
  default = "db.t4g.micro"
}

variable "db_max_wal_size_mb" {
  description = <<-EOT
    Postgres max_wal_size, in MB: how much WAL may accumulate before a
    checkpoint is forced. Sized so that one leave-generation merge (about
    1.3 GB of WAL for a full-size generation) fits inside a single checkpoint
    cycle; at Postgres's 1 GB default the same merge spans five and writes
    4.8 GB. It is also an upper bound on the disk WAL occupies, so keep it well
    under db_allocated_storage.
  EOT
  type        = number
  default     = 4096
}

variable "db_allocated_storage" {
  description = <<-EOT
    The database's storage in GiB. Autoscaling grows it up to five times this,
    and never past RDS's ceiling of 65,536 GiB;
    a value below the current (autoscaled) size is ignored rather than shrunk,
    and a value above it grows the volume. RUNBOOK.md §5 sets it for the DR
    copy from the size of the dump being restored.
  EOT
  type        = number
  default     = 20

  validation {
    # RDS refuses a Postgres instance under 20 GiB -- after the rest of the
    # stack has been built, so a small computed size (RUNBOOK §5, for a young
    # database) failed the apply half-way. Refused at plan instead.
    condition     = var.db_allocated_storage >= 20
    error_message = "db_allocated_storage must be at least 20 (GiB): RDS refuses less."
  }

  validation {
    # Past this the ceiling, capped at RDS's 65,536 GiB, is less than a tenth
    # above the allocation, which RDS refuses at apply.
    condition     = var.db_allocated_storage <= 59578
    error_message = "db_allocated_storage must be at most 59,578 GiB: the autoscaling ceiling stops at RDS's 65,536 and must be a tenth above it."
  }
}

variable "db_storage_type" {
  description = "The database volume's type. gp3 costs what gp2 does and needs no burst credits (rds.tf)."
  type        = string
  default     = "gp3"

  validation {
    condition     = contains(["gp2", "gp3"], var.db_storage_type)
    error_message = "db_storage_type must be gp2 or gp3."
  }
}

variable "scheduled_tasks_enabled" {
  description = <<-EOT
    Whether the scheduled tasks run: the derived-data builder, the nightly
    backup and the restore drill. RUNBOOK §5 turns them off while the DR copy's
    database is being restored -- the builder would fail rows whose inputs are
    not synced yet, and a backup would dump the half-restored database as the
    newest -- and back on with the stack.
  EOT
  type        = bool
  default     = true
}

variable "db_apply_immediately" {
  description = <<-EOT
    Apply database modifications at the apply rather than in the next weekly
    maintenance window: instance class, Multi-AZ, storage, backup window and
    retention, CA certificate, parameter-group association. A class change is
    a restart -- a few minutes with no database -- so with this on, an apply
    that changes the class takes the site down at that moment. On an existing
    stack created without it, check `PendingModifiedValues` first: queued
    changes are applied by the first apply that turns it on.
  EOT
  type        = bool
  default     = true
}

variable "db_backup_retention_days" {
  description = "Length of the RDS point-in-time recovery window, in days."
  type        = number
  default     = 7

  # 0 turns point-in-time recovery off and deletes the automated backups.
  validation {
    condition     = var.db_backup_retention_days >= 1 && var.db_backup_retention_days <= 35
    error_message = "db_backup_retention_days must be 1 to 35 (RDS's range; 0 would turn point-in-time recovery off)."
  }
}

variable "db_multi_az" {
  description = <<-EOT
    Run the database as a Multi-AZ pair. This is availability, not backup: it
    survives an instance or AZ failure without a restore, and replicates a
    mistaken DELETE just as fast as a healthy write. It roughly doubles the
    instance cost, which is why it is opt-in.
  EOT
  type        = bool
  default     = false
}

variable "dr_region" {
  description = <<-EOT
    Second region that artifacts and backups are replicated into. Only has to
    differ from `region`; nothing is served from it. A stack in us-west-2 must
    set it: the same region twice made the backup KMS alias twice and failed
    the first apply half-way (and, had it not, replication into the same
    region protects against nothing).
  EOT
  type        = string
  default     = "us-west-2"

  validation {
    condition     = can(regex("^[a-z]{2}(-[a-z]+)+-[0-9]+$", var.dr_region))
    error_message = "dr_region must be an AWS region name, such as us-west-2."
  }

  validation {
    condition     = var.dr_region != var.region
    error_message = "dr_region must differ from region: backups replicated into their own region do not survive its loss."
  }
}

variable "backup_schedule" {
  description = "EventBridge Scheduler expression for the nightly logical dump."
  type        = string
  default     = "cron(0 3 * * ? *)"
}

variable "backup_restore_drill_schedule" {
  description = "Schedule for the automated restore drill (PLAN.md, \"Drills\")."
  type        = string
  default     = "cron(0 5 1 * ? *)"
}

variable "backup_retention_days" {
  description = "How long a nightly dump is kept before expiry."
  type        = number
  default     = 365

  # After the move to Glacier Instant Retrieval at 30 days: S3 refuses a
  # lifecycle rule that expires an object before it transitions it.
  validation {
    condition     = var.backup_retention_days > 30
    error_message = "backup_retention_days must be more than 30 (dumps move to Glacier Instant Retrieval at 30)."
  }
}

variable "backup_object_lock_days" {
  description = <<-EOT
    Governance-mode Object Lock retention on each backup object. An object
    cannot be deleted or overwritten within this window without the explicit
    s3:BypassGovernanceRetention permission, which is what makes the backups
    resistant to a compromised credential rather than merely versioned.
    Object Lock can only be enabled when the bucket is created.
  EOT
  type        = number
  default     = 30

  validation {
    condition     = var.backup_object_lock_days >= 1
    error_message = "backup_object_lock_days must be at least 1."
  }
}

variable "backup_image" {
  description = <<-EOT
    Image the backup task runs. The official Postgres image, pinned to the
    same major version as the RDS instance: pg_dump refuses to dump a server
    newer than itself, so this and `aws_db_instance.main.engine_version` move
    together.
  EOT
  type        = string
  default     = "public.ecr.aws/docker/library/postgres:16"
}

variable "backup_task_cpu" {
  type    = number
  default = 1024

  validation {
    condition     = contains([256, 512, 1024, 2048, 4096, 8192, 16384], var.backup_task_cpu)
    error_message = "backup_task_cpu must be a Fargate CPU size: 256, 512, 1024, 2048, 4096, 8192 or 16384."
  }
}

variable "backup_task_memory" {
  type    = number
  default = 4096

  validation {
    # Fargate's CPU and memory pairs: refused otherwise only by
    # RegisterTaskDefinition, part-way through an apply.
    condition = (
      (var.backup_task_cpu == 256 && contains([512, 1024, 2048], var.backup_task_memory)) ||
      (var.backup_task_cpu == 512 && var.backup_task_memory >= 1024 && var.backup_task_memory <= 4096 && var.backup_task_memory % 1024 == 0) ||
      (var.backup_task_cpu == 1024 && var.backup_task_memory >= 2048 && var.backup_task_memory <= 8192 && var.backup_task_memory % 1024 == 0) ||
      (var.backup_task_cpu == 2048 && var.backup_task_memory >= 4096 && var.backup_task_memory <= 16384 && var.backup_task_memory % 1024 == 0) ||
      (var.backup_task_cpu == 4096 && var.backup_task_memory >= 8192 && var.backup_task_memory <= 30720 && var.backup_task_memory % 1024 == 0) ||
      (var.backup_task_cpu == 8192 && var.backup_task_memory >= 16384 && var.backup_task_memory <= 61440 && var.backup_task_memory % 4096 == 0) ||
      (var.backup_task_cpu == 16384 && var.backup_task_memory >= 32768 && var.backup_task_memory <= 122880 && var.backup_task_memory % 8192 == 0)
    )
    error_message = "backup_task_memory is not a Fargate memory size for backup_task_cpu's CPU (256 CPU takes 512, 1024 or 2048 MiB; 512 takes 1024-4096; 1024, 2048-8192; 2048, 4096-16384; 4096, 8192-30720, all in 1024 steps; 8192, 16384-61440 in 4096 steps; 16384, 32768-122880 in 8192 steps)."
  }
}

variable "backup_ephemeral_storage_gib" {
  description = <<-EOT
    Scratch space for the nightly dump before it is uploaded. Must exceed the
    compressed dump size; the results tables compress well, but
    position_analysis_moves is the table that will outgrow a default.
  EOT
  type        = number
  default     = 100

  validation {
    condition     = var.backup_ephemeral_storage_gib >= 21 && var.backup_ephemeral_storage_gib <= 200
    error_message = "Fargate ephemeral storage is 21 to 200 GiB."
  }
}

variable "restore_ephemeral_storage_gib" {
  description = <<-EOT
    Disk for the monthly restore drill and the ops task (RUNBOOK.md §2.1), each
    of which holds a downloaded dump *and* a full restored copy of the database
    side by side, with WAL. Fargate's ceiling is 200 GiB, which covers a
    database a little over 150 GiB; the drill refuses to start, naming this
    variable, when the manifest says the database will not fit.
  EOT
  type        = number
  default     = 200

  validation {
    condition     = var.restore_ephemeral_storage_gib >= 21 && var.restore_ephemeral_storage_gib <= 200
    error_message = "Fargate ephemeral storage is 21 to 200 GiB."
  }
}

variable "backup_dump_jobs" {
  description = "pg_dump -j. Parallelism is what makes a large dump finish."
  type        = number
  default     = 4

  validation {
    condition     = var.backup_dump_jobs >= 1
    error_message = "backup_dump_jobs must be at least 1: every nightly dump would fail."
  }
}

variable "restore_drill_enabled" {
  description = <<-EOT
    Run the monthly restore drill. It restores the newest dump into a Postgres
    of its own, inside the drill task, on restore_ephemeral_storage_gib of disk;
    it never touches the production instance.
  EOT
  type        = bool
  default     = true
}

variable "alert_email" {
  description = <<-EOT
    Where every alarm the stack raises is delivered: the site down, a deploy
    the circuit breaker rolled back, the database's storage, CPU and failure
    events, mail failures and SES reputation, and backup and restore-drill
    failures. No default on purpose: an unmonitored backup is the failure mode
    this whole design exists to avoid, so `terraform apply` should refuse to
    run without it.
    SNS sends a subscription confirmation that has to be accepted once.
  EOT
  type        = string

  # A typo leaves the subscription pending forever, and the alarms go nowhere.
  validation {
    condition     = can(regex("^[^@\\s<>,;]+@[^@\\s<>,;]+\\.[^@\\s<>,;]+$", var.alert_email))
    error_message = "alert_email must be one plain email address."
  }
}

variable "task_cpu" {
  type    = number
  default = 512

  validation {
    condition     = contains([256, 512, 1024, 2048, 4096, 8192, 16384], var.task_cpu)
    error_message = "task_cpu must be a Fargate CPU size: 256, 512, 1024, 2048, 4096, 8192 or 16384."
  }
}

variable "task_memory" {
  description = <<-EOT
    The service's task memory in MiB, which the backend and the frontend's
    Nginx share (ecs.tf). 1024: the backend's peak over the first week of
    December 2026 was about 300 MiB, 15% of the 2048 it had, and Nginx serving
    static files takes a few MiB. Raise it before a change that holds more in
    memory -- a sustained MemoryUtilization over 80% is the sign.
  EOT
  type        = number
  default     = 1024

  validation {
    # Fargate's CPU and memory pairs: refused otherwise only by
    # RegisterTaskDefinition, part-way through an apply.
    condition = (
      (var.task_cpu == 256 && contains([512, 1024, 2048], var.task_memory)) ||
      (var.task_cpu == 512 && var.task_memory >= 1024 && var.task_memory <= 4096 && var.task_memory % 1024 == 0) ||
      (var.task_cpu == 1024 && var.task_memory >= 2048 && var.task_memory <= 8192 && var.task_memory % 1024 == 0) ||
      (var.task_cpu == 2048 && var.task_memory >= 4096 && var.task_memory <= 16384 && var.task_memory % 1024 == 0) ||
      (var.task_cpu == 4096 && var.task_memory >= 8192 && var.task_memory <= 30720 && var.task_memory % 1024 == 0) ||
      (var.task_cpu == 8192 && var.task_memory >= 16384 && var.task_memory <= 61440 && var.task_memory % 4096 == 0) ||
      (var.task_cpu == 16384 && var.task_memory >= 32768 && var.task_memory <= 122880 && var.task_memory % 8192 == 0)
    )
    error_message = "task_memory is not a Fargate memory size for task_cpu's CPU (256 CPU takes 512, 1024 or 2048 MiB; 512 takes 1024-4096; 1024, 2048-8192; 2048, 4096-16384; 4096, 8192-30720, all in 1024 steps; 8192, 16384-61440 in 4096 steps; 16384, 32768-122880 in 8192 steps)."
  }
}

variable "desired_count" {
  description = <<-EOT
    Number of tasks of each ECS service, the backend's and the frontend's.
    Must be 1 (0 only while the stack is being built or rebuilt). The
    frontend is stateless (ecs.tf says why it runs one task all the same); the
    backend is not. The correctness of a claim rests on Postgres's locks, but much
    around it is in-process: the dispatch holds (`jobs::DispatchHolds`) that
    keep claims off a job being purged, deleted, seeded or having its
    consensus edited and answer its submissions at once, and the purge count
    the finish check compares to
    tell that a purge landed under it; input-data imports, job exports and
    leave-generation transitions, which a starting instance fails or releases
    when it finds them open, taking them to be a dead process's; the
    scheduler's and the finish check's in-memory state; rate limits, which are
    per process; and SSE, whose subscribers hear only submissions made to their
    own instance. See PLAN.md's primary/secondary split and KL-82 before raising
    it.
  EOT
  type        = number
  default     = 1

  validation {
    condition     = var.desired_count >= 0 && var.desired_count <= 1
    error_message = "birdtest runs as a single instance; see the variable description."
  }
}

variable "alb_guests" {
  description = <<-EOT
    Other sites served by this stack's load balancer (shared_alb.tf), by name:
    each guest's VPC, peered with this one, and that VPC's CIDR block, routed
    from the load balancer's subnets. The guest's own stack makes its target
    group, listener rules (priority 1000 and up), certificate and route back.
    Removing a guest deletes its peering, so the guest's own load balancer (or
    another way in) must serve it first.
  EOT
  type = map(object({
    vpc_id     = string
    cidr_block = string
  }))
  default = {}

  validation {
    condition = alltrue([for g in values(var.alb_guests) :
      can(regex("^vpc-[0-9a-f]+$", g.vpc_id)) && can(cidrhost(g.cidr_block, 0))
    ])
    error_message = "Each alb_guests entry needs a vpc_id (vpc-...) and a cidr_block (e.g. 10.40.0.0/16)."
  }

  validation {
    condition     = alltrue([for g in values(var.alb_guests) : g.cidr_block != var.vpc_cidr])
    error_message = "A guest's cidr_block must not be this stack's vpc_cidr: peered VPCs cannot overlap."
  }
}

variable "acm_certificate_arn" {
  description = <<-EOT
    ACM certificate for the public hostname, in `region`. Required: the backend
    sets Secure cookies, which a browser will not keep over plain HTTP, so the
    site cannot be served without TLS.
  EOT
  type        = string

  # A certificate from another region (ACM's are regional), or another ARN
  # altogether, was refused only by the HTTPS listener, half-way through the
  # apply (KL-62).
  validation {
    condition     = can(regex("^arn:aws[a-z-]*:acm:${var.region}:[0-9]{12}:certificate/[^/]+$", var.acm_certificate_arn))
    error_message = "acm_certificate_arn must be an ACM certificate ARN in region, the stack's region: ACM certificates are regional."
  }
}

variable "min_magpie_version" {
  description = <<-EOT
    The oldest MAGPIE that may contribute (MIN_MAGPIE_VERSION). 0.1.2 is the
    oldest release whose results are right (the backend image pins 0.1.3, which
    only adds behaviour), and a build reporting a lower version is offered
    nothing. Raise it whenever a MAGPIE release fixes results: it is the only
    way to keep a build known to compute something wrong off the fleet. Must not exceed the version the backend image's own
    pinned MAGPIE reports (docker/Dockerfile's MAGPIE_COMMIT), or the backend
    refuses to start: it will not hand out hashes built by a MAGPIE its
    workers may not run.
  EOT
  type        = string
  default     = "0.1.2"

  # What the backend's `Version::parse_strict` takes, which it holds this to at
  # startup (config.rs): two or three dot-separated runs of digits, after
  # trimming. Nine digits at most per part keeps each within its i32. A
  # `v0.2.0` or `0.2.0-rc1` otherwise planned and applied, and the web task
  # and the derived builder (same environment) both refused to start.
  validation {
    condition     = can(regex("^[0-9]{1,9}\\.[0-9]{1,9}(\\.[0-9]{1,9})?$", trimspace(var.min_magpie_version)))
    error_message = "min_magpie_version must be major.minor or major.minor.patch, digits only (no 'v', no '-rc1'), as the backend reads MIN_MAGPIE_VERSION."
  }
}

variable "github_token_parameter_arn" {
  description = <<-EOT
    Optional ARN (not the name) of an SSM SecureString parameter in `region`,
    encrypted with the default aws/ssm key, holding a GitHub token for
    input-data imports (README "Deploying"). Empty for none.
  EOT
  type        = string
  default     = ""

  # The value is both the task's secret source and the execution role's policy
  # resource. A parameter name was refused by IAM half-way through the apply;
  # an ARN in another region planned and applied, and every task then failed
  # to start (KL-62).
  validation {
    condition     = var.github_token_parameter_arn == "" || can(regex("^arn:aws[a-z-]*:ssm:${var.region}:[0-9]{12}:parameter/.+$", var.github_token_parameter_arn))
    error_message = "github_token_parameter_arn must be empty or the ARN of an SSM parameter in region, the stack's region (not the parameter's name): the execution role's policy needs the ARN, and a task cannot read a parameter in another region."
  }
}

# The next three had placeholder defaults under birdtest.example. Forgotten,
# the apply succeeded, every confirmation and reset mail linked to a domain
# nobody owns, and SES was asked to verify it. Required now, and a leftover
# placeholder is refused.

variable "mail_from_address" {
  description = "Envelope From for SES. Must be within ses_domain."
  type        = string

  validation {
    condition     = can(regex("^[^@\\s]+@[^@\\s]+$", var.mail_from_address)) && !endswith(var.mail_from_address, ".example")
    error_message = "mail_from_address must be a real address within ses_domain."
  }

  # SES sends from an address in a verified domain or one of its subdomains;
  # outside them every mail failed, and only the -mail-failed alarm said so
  # (KL-62).
  validation {
    condition = (
      endswith(lower(var.mail_from_address), "@${lower(var.ses_domain)}") ||
      endswith(lower(var.mail_from_address), ".${lower(var.ses_domain)}")
    )
    error_message = "mail_from_address must be at ses_domain or one of its subdomains: SES sends only from a verified domain."
  }
}

variable "ses_domain" {
  description = <<-EOT
    Domain to verify with SES for outbound account mail. A new AWS account's
    SES starts in the sandbox, where it sends only to verified addresses: until
    production access is granted, every confirmation and reset mail to anyone
    else fails. See README.md, "Deploying".
  EOT
  type        = string

  validation {
    condition     = length(var.ses_domain) > 0 && !can(regex("[/:@\\s]", var.ses_domain)) && !endswith(var.ses_domain, ".example")
    error_message = "ses_domain must be a bare domain you own, such as birdtest.org."
  }
}

variable "public_url" {
  description = "Base URL used to build confirmation and password-reset links: the site's https:// origin, no trailing slash."
  type        = string

  validation {
    condition     = can(regex("^https://[^/]+$", var.public_url)) && !can(regex("\\.example$", var.public_url))
    error_message = "public_url must be the site's https:// origin (no path or trailing slash), and not the birdtest.example placeholder."
  }
}

variable "mail_max_per_second" {
  description = <<-EOT
    The most account mails the backend sends a second (MAIL_MAX_PER_SECOND):
    the SES account's maximum send rate, which the SES console shows. 1 while
    the account is in the sandbox; raise it (to 14, SES's usual first rate)
    once production access is granted. Sends past it wait their turn: sent at
    once, a burst of registrations exceeded the rate and SES refused them.
  EOT
  type        = number
  default     = 1

  validation {
    condition     = var.mail_max_per_second >= 1 && var.mail_max_per_second <= 1000 && floor(var.mail_max_per_second) == var.mail_max_per_second
    error_message = "mail_max_per_second must be a whole number from 1 to 1000."
  }
}
