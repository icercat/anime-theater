#!/bin/sh
set -e
# Started with `user:` in compose or --user: use that account as it is.
[ "$(id -u)" = 0 ] || exec anime-theater
mkdir -p /config /downloads
chown "$PUID:$PGID" /config
# Only fix the download folder when it is not writable; it may hold other files.
su-exec "$PUID:$PGID" test -w /downloads || chown "$PUID:$PGID" /downloads
exec su-exec "$PUID:$PGID" anime-theater
