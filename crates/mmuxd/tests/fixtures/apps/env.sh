# env.sh OUT: write the environment and cwd to OUT/env.txt, OUT/cwd.txt, idle.
env > "$1/env.tmp"
mv "$1/env.tmp" "$1/env.txt"
pwd -P > "$1/cwd.txt"
exec sleep 30
