#!/bin/bash

METADATA_TOKEN=$(curl -X PUT "http://169.254.169.254/latest/api/token" -H "X-aws-ec2-metadata-token-ttl-seconds: 21600")
INTERNAL_IP=$(curl -H "X-aws-ec2-metadata-token: $METADATA_TOKEN" http://169.254.169.254/latest/meta-data/local-ipv4)
mkdir -p /etc/luna/ && echo -n "$INTERNAL_IP" > /etc/luna/internal-ip

VERSION=$(curl -s https://api.github.com/repos/flowerinthenight/luna/releases/latest | jq -r ".tag_name")
cd /tmp/ && wget https://github.com/flowerinthenight/luna/releases/download/$VERSION/luna-$VERSION-x86_64-linux.tar.gz
tar xvzf luna-$VERSION-x86_64-linux.tar.gz
cp -v luna /usr/local/bin/luna
chown root:root /usr/local/bin/luna

# Optional startup configuration via environment variables:
#   LUNA_EXTENSIONS, LUNA_EXTENSION_DIRECTORY, LUNA_OFFLINE_EXTENSIONS,
#   LUNA_S3_CREDENTIAL_CHAIN, LUNA_S3_REGION, and LUNA_INIT_SQL.
LUNA_ARGS=""
if [ -n "${LUNA_EXTENSIONS:-}" ]; then
    LUNA_ARGS="${LUNA_ARGS} --extensions '${LUNA_EXTENSIONS}'"
fi
if [ -n "${LUNA_EXTENSION_DIRECTORY:-}" ]; then
    LUNA_ARGS="${LUNA_ARGS} --extension-directory '${LUNA_EXTENSION_DIRECTORY}'"
fi
case "${LUNA_OFFLINE_EXTENSIONS:-}" in
    true|1|yes)
        LUNA_ARGS="${LUNA_ARGS} --offline-extensions"
        ;;
esac
case "${LUNA_S3_CREDENTIAL_CHAIN:-}" in
    true|1|yes)
        LUNA_ARGS="${LUNA_ARGS} --s3-credential-chain"
        ;;
esac
if [ -n "${LUNA_S3_REGION:-}" ]; then
    LUNA_ARGS="${LUNA_ARGS} --s3-region '${LUNA_S3_REGION}'"
fi
if [ -n "${LUNA_INIT_SQL:-}" ]; then
    LUNA_ARGS="${LUNA_ARGS} --init-sql '${LUNA_INIT_SQL}'"
fi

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
