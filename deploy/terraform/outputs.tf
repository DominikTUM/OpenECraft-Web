output "server_ipv4" {
  description = "Create the DNS A record for var.domain with this address."
  value       = hcloud_server.k3s.ipv4_address
}

output "next_steps" {
  value = <<-EOT
    1. DNS: ${var.domain} -> ${hcloud_server.k3s.ipv4_address}
    2. Secrets: kubectl -n openecraft create secret generic parts-server-secrets / project-server-secrets
    3. kubectl apply -f deploy/argocd/openecraft.yaml (after setting host in overlays/prod)
  EOT
}
