# pidfile.sh FILE: append this pid to FILE, then idle.
echo $$ >> "$1"
echo "up $$"
exec sleep 30
