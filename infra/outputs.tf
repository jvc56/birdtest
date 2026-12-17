output "alb_dns_name" {
  description = "Public hostname for the service. Point the site's DNS record here (an alias, with alb_zone_id), and each guest's (shared_alb.tf)."
  value       = aws_lb.main.dns_name
}

# What a guest's stack reads to attach itself to the load balancer
# (shared_alb.tf).
output "alb_zone_id" {
  description = "The load balancer's Route 53 zone, for an alias record."
  value       = aws_lb.main.zone_id
}

output "alb_https_listener_arn" {
  description = "For a guest's listener rules (priority 1000 and up) and its aws_lb_listener_certificate."
  value       = aws_lb_listener.https.arn
}

output "alb_http_listener_arn" {
  description = "Plain http redirects every host to https; a guest adds a rule here only to redirect elsewhere (e.g. www)."
  value       = aws_lb_listener.http.arn
}

output "alb_security_group_id" {
  description = "The load balancer's group, which a guest's tasks admit."
  value       = aws_security_group.alb.id
}

output "vpc_id" {
  description = "A guest's target group's VPC (its targets are addresses across the peering)."
  value       = aws_vpc.main.id
}

output "vpc_cidr" {
  description = "What a guest routes over the peering, back to the load balancer."
  value       = aws_vpc.main.cidr_block
}

output "alb_guest_peering_connection_ids" {
  description = "Each guest's peering connection, by alb_guests' name, for its route back."
  value       = { for k, p in aws_vpc_peering_connection.guest : k => p.id }
}

output "artifacts_bucket" {
  value = aws_s3_bucket.artifacts.bucket
}

output "database_endpoint" {
  description = "RDS endpoint. Reachable only from inside the VPC."
  value       = aws_db_instance.main.endpoint
}

output "ssm_parameter_names" {
  description = "Parameters to create out of band (put-parameter) before the service starts; Terraform never reads them."
  value = [
    local.ssm_database_url_name,
    local.ssm_session_signing_key_name,
  ]
}

# As records, not bare tokens: each is `<token>._domainkey.<ses_domain>`
# CNAME `<token>.dkim.amazonses.com`, which the tokens alone did not say. A
# splat rather than `[0]`: the same tokens, and an empty map, not an error, in
# the plans infra/tests makes against a mock provider, which has no block.
output "ses_dkim_records" {
  description = "Add these CNAME records (name => value) to finish SES domain verification."
  value = {
    for token in flatten(aws_sesv2_email_identity.domain.dkim_signing_attributes[*].tokens) :
    "${token}._domainkey.${var.ses_domain}" => "${token}.dkim.amazonses.com"
  }
}

# Without a DMARC record anyone can send mail as `ses_domain` -- a "reset your
# password" mail included -- and receivers have no policy to judge it by. This
# is the first step: `p=none` enforces nothing. Add `rua=mailto:` a mailbox at
# the domain to receive reports (one elsewhere needs that domain's consent),
# and move to `p=quarantine` once they show birdtest's own mail passing (DKIM
# above, SPF through the MAIL FROM records below).
output "ses_dmarc_record" {
  description = "Add this TXT record, unless the domain has a DMARC record already: a second one voids both."
  value = {
    name = "_dmarc.${var.ses_domain}"
    TXT  = "\"v=DMARC1; p=none\""
  }
}

# ses.tf sends from the custom MAIL FROM domain `mail.<ses_domain>`, which SES
# uses only once these two records exist (until then it falls back to its own,
# and SPF alignment for the domain fails).
output "ses_mail_from_records" {
  description = "Add these DNS records for the custom MAIL FROM domain."
  value = {
    name = "mail.${var.ses_domain}"
    MX   = "10 feedback-smtp.${var.region}.amazonses.com"
    TXT  = "\"v=spf1 include:amazonses.com ~all\""
  }
}

output "backups_bucket" {
  description = "Where nightly logical dumps land. Restores read from here."
  value       = aws_s3_bucket.backups.bucket
}

output "backups_dr_bucket" {
  description = "Cross-region replica of the above. What a region loss restores from."
  value       = aws_s3_bucket.backups_dr.bucket
}

output "artifacts_dr_bucket" {
  value = aws_s3_bucket.artifacts_dr.bucket
}

output "backup_task_definition" {
  description = "Run a backup on demand: aws ecs run-task --task-definition <this>."
  value       = aws_ecs_task_definition.backup.family
}

# What a one-off task inside the VPC needs: `scripts/prod-sql.sh` runs SQL
# against the database this way, and RUNBOOK.md's restores reach it the same
# way. The database is not publicly accessible and nothing else can reach it.
output "cluster_name" {
  value = aws_ecs_cluster.main.name
}

output "service_subnet_ids" {
  value = aws_subnet.public[*].id
}

output "service_security_group_id" {
  description = "The only security group the database accepts connections from."
  value       = aws_security_group.service.id
}

output "db_security_group_id" {
  description = "The database's own security group, for an instance restored beside it (RUNBOOK.md §1)."
  value       = aws_security_group.db.id
}

output "log_group_name" {
  value = aws_cloudwatch_log_group.main.name
}

output "ops_task_definition" {
  description = "The task scripts/prod-sql.sh and scripts/prod-shell.sh run: psql inside the VPC."
  value       = aws_ecs_task_definition.ops.family
}

output "region" {
  description = "The stack's region, which scripts/prod-sql.sh and prod-shell.sh run every AWS call in."
  value       = var.region
}

# The availability zones the stack is in. Pin them into prod.tfvars as `azs`
# after the first apply (README.md, "Deploying"), so that nothing about the
# region's zones later can move a subnet.
output "azs" {
  value = local.azs
}
