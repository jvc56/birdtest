mock_provider "aws" {
  mock_resource "aws_cloudfront_function" {
    defaults = { arn = "arn:aws:cloudfront::123456789012:function/route" }
  }
  mock_resource "aws_cloudfront_distribution" {
    defaults = { arn = "arn:aws:cloudfront::123456789012:distribution/TEST123" }
  }
  mock_resource "aws_cloudfront_key_value_store" {
    defaults = { arn = "arn:aws:cloudfront::123456789012:key-value-store/12345678-1234-1234-1234-123456789abc" }
  }
  mock_resource "aws_s3_bucket" {
    defaults = { arn = "arn:aws:s3:::magpiedx-test" }
  }
  mock_resource "aws_acm_certificate" {
    defaults = {
      arn = "arn:aws:acm:us-east-1:123456789012:certificate/12345678-1234-1234-1234-123456789abc"
      domain_validation_options = [{
        domain_name           = "magpiedx.birdtest.org"
        resource_record_name  = "_test.magpiedx.birdtest.org."
        resource_record_type  = "CNAME"
        resource_record_value = "_test.acm-validations.aws."
      }]
    }
  }
  mock_resource "aws_acm_certificate_validation" {
    defaults = { certificate_arn = "arn:aws:acm:us-east-1:123456789012:certificate/12345678-1234-1234-1234-123456789abc" }
  }
  mock_resource "aws_iam_openid_connect_provider" {
    defaults = { arn = "arn:aws:iam::123456789012:oidc-provider/token.actions.githubusercontent.com" }
  }
}

run "hosting" {
  # The provider is mocked throughout; no AWS operations are performed.
  command = apply
  assert {
    condition     = aws_s3_bucket_public_access_block.site.block_public_policy && aws_s3_bucket_public_access_block.site.restrict_public_buckets
    error_message = "The origin must remain private."
  }
  assert {
    condition     = aws_cloudfront_distribution.site.default_cache_behavior[0].viewer_protocol_policy == "redirect-to-https"
    error_message = "WASM threads require a secure context."
  }
  assert {
    condition = { for header in aws_cloudfront_response_headers_policy.site.custom_headers_config[0].items : header.header => header.value if header.override } == {
      "Cross-Origin-Opener-Policy"   = "same-origin"
      "Cross-Origin-Embedder-Policy" = "require-corp"
      "Cross-Origin-Resource-Policy" = "same-origin"
    }
    error_message = "CloudFront must supply isolation headers itself on every file."
  }
  assert {
    condition = { for behavior in aws_cloudfront_distribution.site.ordered_cache_behavior : behavior.path_pattern => behavior.target_origin_id } == {
      "/api/game_service.GameMetadataService/GetGCG"      = "woogles"
      "/api/game_service.GameMetadataService/GetMetadata" = "woogles"
    }
    error_message = "Only the two calls the app makes may be forwarded to Woogles."
  }
  assert {
    condition     = alltrue([for behavior in aws_cloudfront_distribution.site.ordered_cache_behavior : behavior.cache_policy_id == "4135ea2d-6df8-44a3-9df3-4b5a84be39ad"])
    error_message = "Woogles' answers must not be cached."
  }
  assert {
    condition     = aws_cloudfront_origin_request_policy.woogles.cookies_config[0].cookie_behavior == "none" && aws_cloudfront_origin_request_policy.woogles.query_strings_config[0].query_string_behavior == "none" && tolist(aws_cloudfront_origin_request_policy.woogles.headers_config[0].headers[0].items) == tolist(["Content-Type"])
    error_message = "No cookies, queries or other headers of the visitor's may be forwarded to Woogles."
  }
  assert {
    condition     = jsondecode(aws_iam_role.deploy.assume_role_policy).Statement[0].Condition.StringEquals["token.actions.githubusercontent.com:sub"] == "repo:jvc56/MAGPIE:environment:web"
    error_message = "Only MAGPIE's deploy job may take the role."
  }
  assert {
    condition     = !strcontains(aws_iam_role_policy.deploy.policy, "Delete")
    error_message = "The deploy role must not be able to delete a deploy."
  }
}

run "other_region_refused" {
  command = plan
  variables { region = "us-west-2" }
  expect_failures = [var.region]
}
