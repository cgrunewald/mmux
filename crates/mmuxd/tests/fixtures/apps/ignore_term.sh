# ignore_term.sh: ignore SIGTERM (children inherit the ignore), run forever.
trap '' TERM
echo "ready"
while :; do
  sleep 0.1
done
