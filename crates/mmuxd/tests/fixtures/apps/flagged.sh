# flagged.sh DIR: crash (exit 1) until DIR/ok exists, then stay up.
if [ -f "$1/ok" ]; then
  echo "up"
  exec sleep 30
fi
echo "crash"
exit 1
