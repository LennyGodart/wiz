# wiz-scan 3
# Misst, was in einem Ordner Platz braucht: $1 = Ordner.
# Liest nur Namen, Größen und Daten. Schreibt und ändert nichts.
# Erst kommen die oberen Ebenen dran, dann alle Ordner darunter, viele gleichzeitig.
# Der Server zählt nur je Ordner zusammen, den Rest rechnet wiz am PC.
export LC_ALL=C
top=$1
# Führt der Weg über eine Verknüpfung, dann dorthin: find ginge ihr nicht nach
real=$(cd "$top" 2>/dev/null && pwd -P)
[ -d "$real" ] && top=$real

# Was find auslässt. Gefragt wird nur bei Ordnern, bei jeder Datei wäre es zehnmal so langsam.
# Netzlaufwerke, Kernel und Arbeitsspeicher liegen nicht auf den Platten dieses
# Servers, und Docker blendet jeden Container noch einmal als „merged“ ein.
skip="-path '*/overlay2/*/merged' -o -path '*/rootfs/overlayfs/*'"
for kind in proc sysfs devtmpfs devpts tmpfs cgroup cgroup2 cifs smb3 nfs nfs4 fuse.sshfs fuse.rclone efivarfs \
  debugfs tracefs securityfs pstore bpf mqueue hugetlbfs configfs autofs nsfs; do skip="$skip -o -fstype $kind"; done

# Andere Laufwerke im Ordner zählen nicht mit, sie werden nur genannt (m). Bei / zählt alles.
disks=
[ "$top" = / ] || disks=$(TOP=$top awk '
  function plain(s) { gsub(/\\040/, " ", s); gsub(/\\011/, "\t", s); gsub(/\\134/, "\\", s); return s }
  BEGIN { top = ENVIRON["TOP"]; sub(/\/+$/, "", top); best = -1 }
  {
    n++; src[n] = $1; dir[n] = plain($2); kind[n] = $3
    at = dir[n] == "/" ? "" : dir[n]
    if (length(at) >= best && index(top "/", at "/") == 1) { best = length(at); own = $1; type = $3 }
  }
  END {
    for (i = 1; i <= n; i++) {
      if (src[i] == own || index(dir[i], top "/") != 1) continue
      if (src[i] ~ /^\/dev\// || kind[i] == "zfs") {
        gsub(/[][*?\\]/, "\\\\&", dir[i]); gsub(/\047/, "\047\\\047\047", dir[i])
        printf "-type d -path \047%s\047 -printf \"$other\" -prune -o ", dir[i]
      } else if (kind[i] != type && kind[i] ~ /^[a-z0-9._]+$/) printf "-type d -fstype %s -prune -o ", kind[i]
    }
  }' /proc/self/mounts)

# Ausgabe von find: Gerät Nummer Verweise Art Größe Platz Zeit Tiefe/Name
export line='%D %i %n %y %s %b %T@ %d/%f\0' other='0 0 1 m 0 0 %T@ %d/%f\0'
export tail_="-type d \\( $skip \\) -prune -o $disks"

# Ein Arbeiter. Je Zeile etwas aus einem Ordner P, die Ordner sind fortlaufend nummeriert:
#   b                                        ein neuer Arbeiter fängt an
#   r|d N P Kennung Platz | Dateien darin: Platz Größe Anzahl | Zeit /Name     Ordner, r = ein Startordner
#   f P Platz Größe Zeit /Name               einzelne Datei, schon im Ordner mitgezählt
#   h P Kennung Platz Größe Zeit /Name       Datei mit mehreren Namen, nicht mitgezählt
#   m P Zeit /Name                           anderes Laufwerk
#   x                                        hier fehlt etwas, der Server hat einen Arbeiter beendet
export sum='
BEGIN { n = 0; k = 0; held = 0; min = 0; most = ENVIRON["most"] + 0 }
{
  d = $8 + 0
  if ($4 == "d") { n++; at[d] = n; up[n] = d ? at[d-1] : 0; id[n] = $1 ":" $2; own[n] = $6; tm[n] = $7; nm[n] = substr($0, index($0, "/") + 1); next }
  if (d == 0) next
  p = at[d-1]
  if ($4 == "m") { hl[++h] = "m " p " " int($7) " " substr($0, index($0, "/")); next }
  if ($3 > 1) {
    if (($1, $2) in seen) next
    seen[$1, $2] = 1
    hl[++h] = "h " p " " $1 ":" $2 " " $6 " " $5 " " int($7) " " substr($0, index($0, "/")); next
  }
  a[p] += $6; s[p] += $5; c[p]++
  if ($6 + 0 < min) next
  k++; held++; fa[k] = $6 + 0; fl[k] = $5 " " int($7) " " substr($0, index($0, "/")); fp[k] = p
  while (held > most) { min = min ? min * 4 : 8; for (i in fa) if (fa[i] < min) { delete fa[i]; delete fl[i]; delete fp[i]; held-- } }
}
END {
  if (!n) exit
  print "b"
  for (i = 1; i <= n; i++) printf "%s %d %d %s %s %.0f %.0f %d %d /%s\n", up[i] ? "d" : "r", i, up[i], id[i], own[i], a[i], s[i], c[i], tm[i], nm[i]
  for (i = 1; i <= h; i++) print hl[i]
  for (i in fa) printf "f %d %.0f %s\n", fp[i], fa[i], fl[i]
}'
export work='eval "nice -n 19 find \"\$@\" $depth $tail_ -printf \"\$line\"" | tr "\n\0" "?\n" | nice -n 19 awk "$sum"'
# Geschrieben wird nacheinander: Wer fertig gerechnet hat, wartet, bis die Ausgabe frei ist.
export turn='{ IFS= read -r first || exit 0; flock 9; printf "%s\n" "$first"; cat; } 9</'

# So tief auflisten, bis es genug Ordner zum Verteilen gibt
deep=0 many=0
# (nicht mit -mindepth: darüber ließe find dann auch nichts mehr aus)
list() { eval "find \"\$top\" -maxdepth $deep $tail_ -type d -printf '%d %p\\0'" 2>/dev/null | sed -zn "s/^$deep //p"; }
if command -v flock >/dev/null; then
  while [ $deep -lt 8 ]; do
    deep=$((deep + 1)); many=$(list | tr -dc '\0' | wc -c)
    [ "$many" -ge 1500 ] || [ "$many" -eq 0 ] && break
  done
fi
jobs=$(($(nproc 2>/dev/null || echo 2) * 2))
[ $jobs -gt 16 ] && jobs=16
{
  if [ "$many" -gt 0 ]; then export depth="-maxdepth $deep"; else export depth=; fi
  most=200000 sh -c "$work" sh "$top" || echo x
  if [ "$many" -gt 0 ]; then
    each=$((many / (jobs * 12) + 1))
    export depth= most=$((400000 / (many / each + 1) + 200))
    list | xargs -0 -n $each -P $jobs sh -c "{ $work || echo x; } | $turn" sh || echo x
  fi
} | gzip -4
