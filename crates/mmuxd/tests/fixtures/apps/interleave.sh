# interleave.sh: alternate stdout and stderr lines, then die by SIGUSR1.
for i in 1 2 3 4 5; do
  echo "out$i"
  sleep 0.05
  echo "err$i" >&2
  sleep 0.05
done
kill -USR1 $$
sleep 5
