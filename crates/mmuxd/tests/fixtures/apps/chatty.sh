# chatty.sh: 600 lines of 1 KiB (600 KiB), then one 10 KiB line, then idle.
i=0
while [ "$i" -lt 600 ]; do
  printf '%04d%01020d\n' "$i" 0
  i=$((i + 1))
done
printf 'L%010240d\n' 0
exec sleep 30
