#!/bin/sh

INTERNAL_IP=$(curl -H "Metadata-Flavor: Google" http://metadata.google.internal/computeMetadata/v1/instance/network-interfaces/0/ip)
mkdir -p /etc/luna/ && echo -n "$INTERNAL_IP" > /etc/luna/internal-ip

VERSION=$(curl -s https://api.github.com/repos/flowerinthenight/luna/releases/latest | jq -r ".tag_name")
cd /tmp/ && wget https://github.com/flowerinthenight/luna/releases/download/$VERSION/luna-$VERSION-x86_64-linux.tar.gz
tar xvzf luna-$VERSION-x86_64-linux.tar.gz
cp -v luna /usr/local/bin/luna
chown root:root /usr/local/bin/luna

get_attr() {
  curl -sf -H "Metadata-Flavor: Google" \
    "http://metadata.google.internal/computeMetadata/v1/instance/attributes/$1" 2>/dev/null || true
}

LUNA_ARGS=""
append_flag() {
  flag="$1"
  val="$2"
  if [ -n "$val" ]; then
    escaped=$(printf '%s' "$val" | sed "s/'/'\\\\''/g")
    LUNA_ARGS="$LUNA_ARGS $flag '$escaped'"
  fi
}

append_flag "--memory-limit" "$(get_attr luna-memory-limit)"
append_flag "--temp-directory" "$(get_attr luna-temp-directory)"
append_flag "--max-temp-directory-size" "$(get_attr luna-max-temp-directory-size)"
append_flag "--max-concurrent-queries" "$(get_attr luna-max-concurrent-queries)"
append_flag "--duckdb-threads" "$(get_attr luna-duckdb-threads)"
# Note: GCE instance metadata is convenient for VPC-internal testing; prefer Secret Manager in production.
append_flag "--passwd" "$(get_attr luna-passwd)"

cat >/usr/lib/systemd/system/luna.service <<EOL
[Unit]
Description=Luna in-memory OLAP SQL server

[Service]
Type=simple
Restart=always
RestartSec=10
ExecStart=/usr/bin/sh -c "RUST_LOG=info /usr/local/bin/luna${LUNA_ARGS}"

[Install]
WantedBy=multi-user.target
EOL

systemctl daemon-reload
systemctl enable luna
systemctl start luna
systemctl status luna
