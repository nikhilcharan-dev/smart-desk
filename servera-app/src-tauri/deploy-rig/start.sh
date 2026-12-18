#!/bin/sh
# Makes the sample repository, then runs cron, nginx and sshd.
set -e
if [ ! -d /srv/git/shop.git ]; then
  cp -r /opt/sample /tmp/shop
  cd /tmp/shop
  find . -type f -exec sed -i 's/\r$//' {} +
  git init -q -b main
  git -c user.name=rig -c user.email=rig@localhost add -A
  git -c user.name=rig -c user.email=rig@localhost commit -q -m "first release"
  git clone -q --bare /tmp/shop /srv/git/shop.git
  chown -R deploy: /srv/git
fi
cron
nginx
exec /usr/sbin/sshd -D
