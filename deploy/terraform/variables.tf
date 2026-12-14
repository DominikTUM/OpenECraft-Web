variable "hcloud_token" {
  description = "Hetzner Cloud API token (project, read and write). Pass via TF_VAR_hcloud_token."
  type        = string
  sensitive   = true
}

variable "name" {
  description = "Name prefix of all resources."
  type        = string
  default     = "openecraft"
}

variable "domain" {
  description = "PLACEHOLDER: public host of the app (DNS A record to the server IP)."
  type        = string
  default     = "app.example.com"
}

variable "letsencrypt_email" {
  description = "PLACEHOLDER: contact address for Let's Encrypt."
  type        = string
  default     = "admin@example.com"
}

variable "ssh_public_key" {
  description = "PLACEHOLDER: public SSH key for the server (contents of id_ed25519.pub)."
  type        = string
  default     = "ssh-ed25519 AAAA-PLACEHOLDER"
}

variable "admin_cidrs" {
  description = "PLACEHOLDER: networks allowed to reach SSH (22) and the Kubernetes API (6443)."
  type        = list(string)
  default     = ["203.0.113.10/32"]
}

variable "server_type" {
  description = "Hetzner server type (CPX41: 8 vCPU, 16 GB)."
  type        = string
  default     = "cpx41"
}

variable "location" {
  description = "Hetzner location (fsn1 Falkenstein, nbg1 Nuremberg, hel1 Helsinki)."
  type        = string
  default     = "fsn1"
}

variable "k3s_version" {
  description = "k3s release channel or version."
  type        = string
  default     = "stable"
}

variable "argocd_manifests_url" {
  description = "ArgoCD install manifest, applied once after k3s is up."
  type        = string
  default     = "https://raw.githubusercontent.com/argoproj/argo-cd/stable/manifests/install.yaml"
}
