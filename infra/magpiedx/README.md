# MAGPIEdx web app: magpiedx.birdtest.org

MAGPIE owns the app and deploys it, with its **Deploy web** workflow. This
directory is only what it is deployed to, as an independent Terraform root:
it has no access to Birdtest's accounts, database, contributors or ECS
service, and none to `infra/magpie`, the first browser version at
magpie.birdtest.org.

- A private S3 bucket holds every deploy, each in a folder of its own such as
  `web-v0.1.0-52041928255-1/`. Files that have been live never change.
- CloudFront serves it at the root of magpiedx.birdtest.org, with the COOP,
  COEP and CORP headers the engine's threads need.
- Two addresses under `/api/` go to woogles.io instead: the calls that give a
  game's GCG and its details. Woogles lets no other site's page read its
  games, so the app asks this site. Woogles gets which game is asked for and,
  from CloudFront, the visitor's IP address, as if they had asked it
  themselves, but no cookies. Nothing else is forwarded, and CloudFront keeps
  none of the answers.
- A key-value store has one key, `release`: the folder that is live. The
  function in `route.js` reads it on each request, so a deploy goes live, or
  is rolled back, all at once, with no cache to clear. Terraform doesn't manage
  the key, so applying this never changes what is live.
- The workflow signs in with the token GitHub gives each run (OIDC), to a
  role that can add deploys and choose the live one, and nothing else. There
  is no AWS key in GitHub. AWS trusts any job in MAGPIE's `web` environment,
  so **that environment must be limited to main** (MAGPIE's `gui/LAUNCH.md`,
  step 0).

## Create it once

Use the owner's normal AWS login. Do **not** use the main
`birdtest/terraform.tfstate` key or run `scripts/deploy.sh` for this. Create
the ignored `infra/magpiedx/backend.tf`, with the same state bucket as the main
stack and a **different key**:

```hcl
terraform {
  backend "s3" {
    bucket       = "<existing-state-bucket>"
    key          = "birdtest/magpiedx/terraform.tfstate"
    region       = "<state-bucket-region>"
    use_lockfile = true
  }
}
```

The S3 lock file needs Terraform 1.10 or newer. From the Birdtest checkout:

```sh
terraform -chdir=infra/magpiedx init
terraform -chdir=infra/magpiedx plan -out=bootstrap.plan
```

The first plan must only add: 20 resources, with nothing changed or destroyed.
They include the certificate and the DNS records, since birdtest.org is in
Route 53. Then apply it, which waits for the certificate and for CloudFront,
usually several minutes:

```sh
terraform -chdir=infra/magpiedx apply bootstrap.plan
```

https://magpiedx.birdtest.org/ now answers 503, "MAGPIEdx is not published
yet." Tell MAGPIE where to deploy. None of these are secret:

```sh
output() { terraform -chdir=infra/magpiedx output -raw "$1"; }
gh variable set WEB_BUCKET -R jvc56/MAGPIE --body "$(output bucket)"
gh variable set WEB_DEPLOY_ROLE -R jvc56/MAGPIE --body "$(output deploy_role)"
gh variable set WEB_KEY_VALUE_STORE -R jvc56/MAGPIE --body "$(output key_value_store)"
```

If the apply says the GitHub identity provider already exists, something else
in the account made it (an account has only one): import it rather than making
a second.

## Change it later

Merging a change here applies nothing. From an up-to-date checkout of main,
with `backend.tf` in place:

```sh
terraform -chdir=infra/magpiedx plan -out=change.plan
terraform -chdir=infra/magpiedx apply change.plan
```

Read the plan before applying it: nothing should be destroyed. The live
deploy stays as it is.

## Afterwards

Deploying and rolling back are MAGPIE's `gui/LAUNCH.md`, step 2. Each deploy
is about 1 GB, which S3 keeps for a few cents a month. Old ones can be deleted
by hand, except the live one and one to roll back to. CloudFront's traffic is
free up to 1 TB a month; past that it is charged by the GB.

## Checks without AWS access

```sh
terraform -chdir=infra/magpiedx init -backend=false
terraform -chdir=infra/magpiedx validate
terraform -chdir=infra/magpiedx test
node scripts/magpiedx-route-test.cjs
```
