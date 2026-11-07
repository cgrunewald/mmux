# counted.sh DIR LONG_RUN SECS: count runs in DIR/count; run number LONG_RUN
# stays up SECS seconds first; every run exits 1.
n=$(cat "$1/count" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > "$1/count"
echo "run $n"
if [ "$n" -eq "$2" ]; then
  sleep "$3"
fi
exit 1
