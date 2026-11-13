#!/bin/bash
# Guest only. The recording consists of timestamped render captures from the real app.
set -euo pipefail
[[ ${MMUX_IN_VM:-} == 1 ]] || exit 2
tmp=$(mktemp -d /tmp/mmuxreel.XXXXXX)
app=app/build/mmux.app/Contents/MacOS
mkdir "$tmp/config"
export MMUX_HERDR_HOME="$PWD/home" MMUX_HERDR_OFFLINE=1 MMUX_CONFIG="$tmp/config/config.toml" MMUX_ALERTS=log
pid=
stop(){ if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; pid=; fi; }
trap stop EXIT
for skin in atlas proof orbit; do
 printf '[theme]\nname = "%s"\n' "$skin" > "$MMUX_CONFIG"
 export MMUX_CTL="$tmp/$skin.sock"
 "$app/mmux" --config "$tmp/config" --data "$tmp/$skin" --offscreen --size 1360x816 --fixture "$PWD/scene.json" --ctl-socket "$MMUX_CTL" > "$tmp/$skin.log" 2>&1 &
 pid=$!
 sleep 2
 "$app/mmux-ctl" run "herdr layout $skin"
 sleep 1
 mkdir -p docs/img/raw/$skin
 perl -MTime::HiRes=time,sleep -MJSON::PP - "$skin" "$app/mmux-ctl" <<'PERL'
my ($s,$ctl)=@ARGV;
my %events=(atlas=>[[5.6,'focus right'],[7.65,'zoom'],[10.15,'zoom']],proof=>[],orbit=>[[2,'focus right'],[4,'focus down'],[7.0,'zoom'],[9.4,'zoom'],[10.7,'focus left']]);
my %duration=(atlas=>11,proof=>5,orbit=>12);
my $root="docs/img/raw/$s";open my $log,'>',"$root/take.tsv" or die;
my $start=time; my $n=0;
while((my $at=time-$start)<$duration{$s}+.3){
 if(@{$events{$s}} && $at >= $events{$s}[0][0]){
 my $cmd=shift @{$events{$s}};my $r=`$ctl run "$cmd->[1]"`;die "$cmd->[1]: $r" if $? || !decode_json($r)->{state_after}{pane};
 print "$s $at @$cmd $r";
 }
 my $f=sprintf("%04d.png",$n++);
 my $res=`$ctl shot "$root/$f" --scale 2`;die $res if $? || decode_json($res)->{w}!=2720;
 print $log "$at\t$f\n";
 sleep .09;
}
die 'events missing' if @{$events{$s}};
PERL
 stop
done
