# alloc.sh MB: hold about MB MiB in a shell variable, then idle.
x=$(head -c $(($1 * 1048576)) /dev/zero | tr '\0' a)
echo "holding ${#x} bytes"
while :; do
  sleep 1
done
