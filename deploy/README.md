# Deployment (SaaS plan, phase 1)

Existing images on k3s, unchanged: web editor, parts server, project server.

Local (needs Docker, k3d, kubectl):

    k3d cluster create --config deploy/k3d/cluster.yaml
    kubectl apply -k deploy/kustomize/overlays/dev
    # http://openecraft.localhost:8080  (servers at /parts and /projects)

Images come from `ghcr.io/dominiktum/…`, built by the docker workflows of this repo.
Production: `deploy/argocd/openecraft.yaml`, overlay `overlays/prod` (host and issuer
are placeholders). One replica with a volume each until phase 4.

## Hetzner (terraform/)

Placeholders to replace in `terraform.tfvars`: `domain`, `letsencrypt_email`,
`ssh_public_key`, `admin_cidrs`. Token via `TF_VAR_hcloud_token`.

    cd deploy/terraform && terraform init && terraform apply

Installs k3s (Traefik included), cert-manager with a `letsencrypt` ClusterIssuer and
ArgoCD on one server. State is local; move it to a remote backend before real use.
Set the same host in `kustomize/overlays/prod`.
