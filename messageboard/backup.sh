#!/bin/sh
set -eu

cd /
DATA_DIR="${DATA_DIR:-/var/lib/messageboard-disco}"
BACKUP_DIR="${BACKUP_DIR:-/var/backups/messageboard-disco}"
RETENTION_DAYS="${RETENTION_DAYS:-14}"
state_file="$DATA_DIR/state.json"
uploads_dir="$DATA_DIR/uploads"
ts="$(date +%Y%m%d-%H%M%S)"

mkdir -p "$BACKUP_DIR"

if [ -f "$state_file" ]; then
  gzip -c "$state_file" > "$BACKUP_DIR/messageboard-$ts.json.gz"
fi

if [ -d "$uploads_dir" ]; then
  tar -C "$uploads_dir" -cf - . | gzip > "$BACKUP_DIR/uploads-$ts.tar.gz"
fi

find "$BACKUP_DIR" -name "messageboard-*.json.gz" -mtime +"$RETENTION_DAYS" -delete
find "$BACKUP_DIR" -name "uploads-*.tar.gz" -mtime +"$RETENTION_DAYS" -delete
