resource "hcloud_ssh_key" "admin" {
  name       = "${var.name}-admin"
  public_key = var.ssh_public_key
}

resource "hcloud_firewall" "k3s" {
  name = "${var.name}-k3s"

  rule {
    description = "SSH"
    direction   = "in"
    protocol    = "tcp"
    port        = "22"
    source_ips  = var.admin_cidrs
  }
  rule {
    description = "Kubernetes API"
    direction   = "in"
    protocol    = "tcp"
    port        = "6443"
    source_ips  = var.admin_cidrs
  }
  rule {
    description = "HTTP (Let's Encrypt, redirect to HTTPS)"
    direction   = "in"
    protocol    = "tcp"
    port        = "80"
    source_ips  = ["0.0.0.0/0", "::/0"]
  }
  rule {
    description = "HTTPS"
    direction   = "in"
    protocol    = "tcp"
    port        = "443"
    source_ips  = ["0.0.0.0/0", "::/0"]
  }
  rule {
    description = "ICMP"
    direction   = "in"
    protocol    = "icmp"
    source_ips  = ["0.0.0.0/0", "::/0"]
  }
}

resource "hcloud_server" "k3s" {
  name         = "${var.name}-k3s"
  server_type  = var.server_type
  image        = "ubuntu-24.04"
  location     = var.location
  ssh_keys     = [hcloud_ssh_key.admin.id]
  firewall_ids = [hcloud_firewall.k3s.id]

  user_data = templatefile("${path.module}/cloud-init.yaml.tftpl", {
    k3s_version          = var.k3s_version
    domain               = var.domain
    letsencrypt_email    = var.letsencrypt_email
    argocd_manifests_url = var.argocd_manifests_url
  })

  # A change of the cloud-init must not rebuild a running server (and its data).
  lifecycle {
    ignore_changes = [user_data, ssh_keys]
  }
}
