# The load balancer is shared: another site in this account (a "guest", such as
# acrodont) is served by it rather than by a load balancer of its own, which
# costs about $16.50 a month and $7.30 more for its two public addresses. The
# guest's tasks stay in its own VPC; the two VPCs are peered, and the guest's
# target group -- in this VPC, of type ip -- names its tasks' private addresses
# across the peering (ECS: "When using ip target type, cross-VPC connectivity
# is supported").
#
# This stack owns the load balancer, its listeners, the peering and the route
# from here to the guest. The guest's stack owns everything else of its own,
# reading this stack's outputs: its target group (vpc_id = this VPC), its
# listener rules (priority 1000 and up: birdtest's are under 1000, and a rule
# naming no host would take birdtest's traffic), its certificate
# (aws_lb_listener_certificate on the https listener), its route back to
# vpc_cidr over the peering, its tasks' ingress from the load balancer's group
# (a group across a peering in one region can be named), and its DNS record
# (an alias to alb_dns_name / alb_zone_id).
#
# What a guest inherits from this load balancer:
#   - idle_timeout 300 (ecs.tf): its servers' keep-alive must outlast it, or a
#     pooled connection the server closes first answers 502;
#   - drop_invalid_header_fields is off: header names with underscores reach
#     its servers (Nginx's ignore_invalid_headers drops them by default);
#   - plain http is redirected to https for every host (ecs.tf), and a host no
#     rule names is answered 404;
#   - the api_5xx alarm (ecs.tf) counts the load balancer's own 5xx answers,
#     the guest's among them.

locals {
  # The host birdtest's listener rules name: public_url's, which its
  # validation keeps to a bare https:// origin.
  site_host = trimprefix(var.public_url, "https://")
}

# Same account and region, so the request accepts itself.
resource "aws_vpc_peering_connection" "guest" {
  for_each    = var.alb_guests
  vpc_id      = aws_vpc.main.id
  peer_vpc_id = each.value.vpc_id
  auto_accept = true
  tags        = merge(local.tags, { Name = "${local.name}-${each.key}" })
}
