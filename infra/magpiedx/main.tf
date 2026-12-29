# An independent Terraform root/state, like infra/magpie: no dependency on
# Birdtest's ECS service, database or deploy.sh. MAGPIE builds and deploys the
# app (its Deploy web workflow); this is only what it is deployed to.
terraform {
  required_version = ">= 1.9"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 5.0"
    }
  }
}

provider "aws" {
  region = var.region
}

variable "region" {
  description = "CloudFront takes its certificate from us-east-1 only."
  type        = string
  default     = "us-east-1"
  validation {
    condition     = var.region == "us-east-1"
    error_message = "CloudFront needs its ACM certificate in us-east-1."
  }
}

variable "zone_name" {
  description = "The Route 53 hosted zone domain_name is in."
  type        = string
  default     = "birdtest.org"
}

variable "domain_name" {
  type    = string
  default = "magpiedx.birdtest.org"
}

variable "github_repository" {
  description = "The repository whose Deploy web workflow may deploy."
  type        = string
  default     = "jvc56/MAGPIE"
}

variable "github_environment" {
  description = "The GitHub environment that workflow's deploy job runs in. GitHub must limit it to main."
  type        = string
  default     = "web"
}

# ---- The site's files ----

resource "aws_s3_bucket" "site" {
  bucket_prefix = "birdtest-magpiedx-"
  # Every deploy stays, for rollback; no expiry or force_destroy.
}

resource "aws_s3_bucket_public_access_block" "site" {
  bucket                  = aws_s3_bucket.site.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_ownership_controls" "site" {
  bucket = aws_s3_bucket.site.id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "site" {
  bucket = aws_s3_bucket.site.id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm = "AES256"
    }
  }
}

resource "aws_s3_bucket_policy" "cloudfront" {
  bucket = aws_s3_bucket.site.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "cloudfront.amazonaws.com" }
      Action    = "s3:GetObject"
      Resource  = "${aws_s3_bucket.site.arn}/web-v*"
      Condition = { StringEquals = { "AWS:SourceArn" = aws_cloudfront_distribution.site.arn } }
      }, {
      # With this, a missing file is a 404 rather than a 403.
      Effect    = "Allow"
      Principal = { Service = "cloudfront.amazonaws.com" }
      Action    = "s3:ListBucket"
      Resource  = aws_s3_bucket.site.arn
      Condition = { StringEquals = { "AWS:SourceArn" = aws_cloudfront_distribution.site.arn } }
    }]
  })
}

# ---- The certificate and the address ----

data "aws_route53_zone" "site" {
  name = var.zone_name
}

resource "aws_acm_certificate" "site" {
  domain_name       = var.domain_name
  validation_method = "DNS"
  lifecycle {
    create_before_destroy = true
  }
}

locals {
  # One name on the certificate, so one record to prove it's ours.
  validation = tolist(aws_acm_certificate.site.domain_validation_options)[0]
}

resource "aws_route53_record" "validation" {
  zone_id = data.aws_route53_zone.site.zone_id
  name    = local.validation.resource_record_name
  type    = local.validation.resource_record_type
  records = [local.validation.resource_record_value]
  ttl     = 300
}

resource "aws_acm_certificate_validation" "site" {
  certificate_arn         = aws_acm_certificate.site.arn
  validation_record_fqdns = [aws_route53_record.validation.fqdn]
}

resource "aws_route53_record" "site" {
  for_each = toset(["A", "AAAA"])
  zone_id  = data.aws_route53_zone.site.zone_id
  name     = var.domain_name
  type     = each.key
  alias {
    name                   = aws_cloudfront_distribution.site.domain_name
    zone_id                = aws_cloudfront_distribution.site.hosted_zone_id
    evaluate_target_health = false
  }
}

# ---- CloudFront ----

resource "aws_cloudfront_origin_access_control" "site" {
  name                              = aws_s3_bucket.site.id
  origin_access_control_origin_type = "s3"
  signing_behavior                  = "always"
  signing_protocol                  = "sigv4"
}

# Holds one key, `release`: the version the site is. The deploy workflow sets
# it, not Terraform, so applying this never changes what is live.
resource "aws_cloudfront_key_value_store" "site" {
  name    = "birdtest-magpiedx"
  comment = "Which deploy magpiedx.birdtest.org serves"
}

resource "aws_cloudfront_function" "route" {
  name                         = "birdtest-magpiedx-route"
  runtime                      = "cloudfront-js-2.0"
  publish                      = true
  code                         = file("${path.module}/route.js")
  key_value_store_associations = [aws_cloudfront_key_value_store.site.arn]
}

resource "aws_cloudfront_response_headers_policy" "site" {
  name = "birdtest-magpiedx"
  # The engine's threads need a cross-origin isolated page (MAGPIE's
  # gui/public/_headers).
  custom_headers_config {
    items {
      header   = "Cross-Origin-Opener-Policy"
      value    = "same-origin"
      override = true
    }
    items {
      header   = "Cross-Origin-Embedder-Policy"
      value    = "require-corp"
      override = true
    }
    items {
      header   = "Cross-Origin-Resource-Policy"
      value    = "same-origin"
      override = true
    }
  }
  security_headers_config {
    content_type_options {
      override = true
    }
    frame_options {
      frame_option = "DENY"
      override     = true
    }
    strict_transport_security {
      access_control_max_age_sec = 31536000
      override                   = true
    }
  }
}

# Woogles lets no other site's page read its games, so the app asks this site
# for them, and CloudFront asks Woogles. Only the two calls the app makes are
# forwarded: a game's GCG, and its details (players, event, day). No other
# site's page can read the answers from here either: they carry the site's
# own headers, and none that share them.
locals {
  woogles_calls = [
    "/api/game_service.GameMetadataService/GetGCG",
    "/api/game_service.GameMetadataService/GetMetadata",
  ]
}

# Of the visitor's request, Woogles gets the body, which names the game, and
# the body's type, without which it refuses the call. No cookies. CloudFront
# itself adds the visitor's address (X-Forwarded-For), as for any such origin.
resource "aws_cloudfront_origin_request_policy" "woogles" {
  name    = "birdtest-magpiedx-woogles"
  comment = "Only the body and its type go to Woogles"
  cookies_config {
    cookie_behavior = "none"
  }
  headers_config {
    header_behavior = "whitelist"
    headers {
      items = ["Content-Type"]
    }
  }
  query_strings_config {
    query_string_behavior = "none"
  }
}

# The site's headers, without the cookie Woogles gives every caller.
resource "aws_cloudfront_response_headers_policy" "woogles" {
  name = "birdtest-magpiedx-woogles"
  custom_headers_config {
    items {
      header   = "Cache-Control"
      value    = "no-store"
      override = true
    }
    items {
      header   = "Cross-Origin-Resource-Policy"
      value    = "same-origin"
      override = true
    }
  }
  remove_headers_config {
    items {
      header = "Set-Cookie"
    }
  }
  security_headers_config {
    content_type_options {
      override = true
    }
    strict_transport_security {
      access_control_max_age_sec = 31536000
      override                   = true
    }
  }
}

resource "aws_cloudfront_distribution" "site" {
  enabled         = true
  is_ipv6_enabled = true
  http_version    = "http2and3"
  comment         = "MAGPIEdx web app"
  aliases         = [var.domain_name]
  price_class     = "PriceClass_100"
  origin {
    origin_id                = "site"
    domain_name              = aws_s3_bucket.site.bucket_regional_domain_name
    origin_access_control_id = aws_cloudfront_origin_access_control.site.id
  }
  origin {
    origin_id   = "woogles"
    domain_name = "woogles.io"
    custom_origin_config {
      http_port              = 80
      https_port             = 443
      origin_protocol_policy = "https-only"
      origin_ssl_protocols   = ["TLSv1.2"]
    }
  }
  dynamic "ordered_cache_behavior" {
    for_each = local.woogles_calls
    content {
      path_pattern           = ordered_cache_behavior.value
      target_origin_id       = "woogles"
      viewer_protocol_policy = "https-only"
      # The calls are POSTs, which CloudFront allows only along with the rest;
      # Woogles refuses the others.
      allowed_methods = ["GET", "HEAD", "OPTIONS", "PUT", "POST", "PATCH", "DELETE"]
      cached_methods  = ["GET", "HEAD"]
      compress        = true
      # AWS managed CachingDisabled: CloudFront keeps no POST's answer.
      cache_policy_id            = "4135ea2d-6df8-44a3-9df3-4b5a84be39ad"
      origin_request_policy_id   = aws_cloudfront_origin_request_policy.woogles.id
      response_headers_policy_id = aws_cloudfront_response_headers_policy.woogles.id
    }
  }
  default_cache_behavior {
    target_origin_id       = "site"
    viewer_protocol_policy = "redirect-to-https"
    allowed_methods        = ["GET", "HEAD"]
    cached_methods         = ["GET", "HEAD"]
    compress               = true
    # AWS managed CachingOptimized: no cookies, queries or Authorization go to S3.
    cache_policy_id            = "658327ea-f89d-4fab-a63d-7e88639e58f6"
    response_headers_policy_id = aws_cloudfront_response_headers_policy.site.id
    function_association {
      event_type   = "viewer-request"
      function_arn = aws_cloudfront_function.route.arn
    }
  }
  # A missing file stays an error, never the app's HTML page, and isn't kept.
  custom_error_response {
    error_code            = 403
    error_caching_min_ttl = 0
  }
  custom_error_response {
    error_code            = 404
    error_caching_min_ttl = 0
  }
  restrictions {
    geo_restriction {
      restriction_type = "none"
    }
  }
  viewer_certificate {
    acm_certificate_arn      = aws_acm_certificate_validation.site.certificate_arn
    ssl_support_method       = "sni-only"
    minimum_protocol_version = "TLSv1.2_2021"
  }
}

# ---- MAGPIE's Deploy web workflow ----

# GitHub signs a short-lived token for each workflow run, which AWS checks, so
# there is no AWS key to keep in GitHub. An account has one such provider.
resource "aws_iam_openid_connect_provider" "github" {
  url            = "https://token.actions.githubusercontent.com"
  client_id_list = ["sts.amazonaws.com"]
}

resource "aws_iam_role" "deploy" {
  name        = "birdtest-magpiedx-deploy"
  description = "MAGPIE's Deploy web workflow: uploads the web app and makes it live"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Federated = aws_iam_openid_connect_provider.github.arn }
      Action    = "sts:AssumeRoleWithWebIdentity"
      Condition = { StringEquals = {
        "token.actions.githubusercontent.com:aud" = "sts.amazonaws.com"
        "token.actions.githubusercontent.com:sub" = "repo:${var.github_repository}:environment:${var.github_environment}"
      } }
    }]
  })
}

# It can add deploys and choose the live one, and nothing else: no deleting,
# and nothing of Birdtest's.
resource "aws_iam_role_policy" "deploy" {
  name = "deploy"
  role = aws_iam_role.deploy.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect   = "Allow"
      Action   = "s3:ListBucket"
      Resource = aws_s3_bucket.site.arn
      }, {
      Effect   = "Allow"
      Action   = ["s3:GetObject", "s3:PutObject", "s3:AbortMultipartUpload"]
      Resource = "${aws_s3_bucket.site.arn}/web-v*"
      }, {
      Effect = "Allow"
      Action = [
        "cloudfront-keyvaluestore:DescribeKeyValueStore",
        "cloudfront-keyvaluestore:GetKey",
        "cloudfront-keyvaluestore:PutKey",
      ]
      Resource = aws_cloudfront_key_value_store.site.arn
    }]
  })
}

output "deploy_role" {
  description = "MAGPIE's repository variable WEB_DEPLOY_ROLE."
  value       = aws_iam_role.deploy.arn
}
output "bucket" {
  description = "MAGPIE's repository variable WEB_BUCKET."
  value       = aws_s3_bucket.site.id
}
output "key_value_store" {
  description = "MAGPIE's repository variable WEB_KEY_VALUE_STORE."
  value       = aws_cloudfront_key_value_store.site.arn
}
output "url" {
  value = "https://${var.domain_name}/"
}
