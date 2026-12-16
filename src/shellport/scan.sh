# Misst, was in einem Ordner Platz braucht: $1 = Ordner.
# Liest nur Namen, Größen und Daten. Schreibt und ändert nichts.
# Der Server rechnet die Summen der Ordner selbst aus und schickt sie gepackt, das Größte zuerst.
export LC_ALL=C

# Netzlaufwerke, Kernel und Arbeitsspeicher liegen nicht auf den Platten dieses Servers.
# Docker blendet jeden Container noch einmal als „merged“ ein.
nice -n 19 find "$1" \( \
  -fstype proc -o -fstype sysfs -o -fstype devtmpfs -o -fstype devpts -o -fstype tmpfs -o -fstype cgroup -o -fstype cgroup2 \
  -o -fstype cifs -o -fstype smb3 -o -fstype nfs -o -fstype nfs4 -o -fstype fuse.sshfs -o -fstype fuse.rclone \
  -o -fstype efivarfs -o -fstype debugfs -o -fstype tracefs -o -fstype securityfs -o -fstype pstore -o -fstype bpf \
  -o -fstype mqueue -o -fstype hugetlbfs -o -fstype configfs -o -fstype autofs -o -fstype nsfs \
  -o -path '*/overlay2/*/merged' -o -path '*/rootfs/overlayfs/*' \
  \) -prune -o -printf '%D %i %n %y %s %b %T@ %d/%f\0' |
tr '\n\0' '?\n' |
nice -n 19 awk '
# Ausgabe: Summe Nummer Elternnummer d|f eigener-Platz Größe Dateien Ordner Zeit /Name
# Dateien haben Nummern nach allen Ordnern. Von sehr vielen Dateien bleiben nur die größten einzeln.
BEGIN { skip = -1; n = 0; k = 0; held = 0; min = 0 }
{
  d = $8 + 0; name = substr($0, index($0, "/") + 1)
  if (skip >= 0) { if (d > skip) next; skip = -1 }
  if ($4 == "d" || $3 > 1) { key = $1 " " $2; if (key in seen) { if ($4 == "d") skip = d; next } seen[key] = 1 }
  t = $7; sub(/\..*/, "", t)
  if ($4 == "d") { n++; at[d] = n; up[n] = d ? at[d-1] : 0; nm[n] = name; tm[n] = t; own[n] = $6 + 0; a[n] = $6 + 0; next }
  if (d == 0) next
  p = at[d-1]; a[p] += $6; s[p] += $5; c[p]++
  if ($6 + 0 < min) next
  k++; held++; fa[k] = $6 + 0; fl[k] = p " f " $6 " " $5 " 1 0 " t " /" name
  while (held > 200000) { min = min ? min * 4 : 8; for (i in fa) if (fa[i] < min) { delete fa[i]; delete fl[i]; held-- } }
}
END {
  for (i = n; i > 1; i--) { p = up[i]; a[p] += a[i]; s[p] += s[i]; c[p] += c[i]; g[p] += g[i] + 1 }
  for (i = 1; i <= n; i++) printf "%.0f %.0f %.0f d %.0f %.0f %.0f %.0f %s /%s\n", a[i], i, up[i], own[i], s[i], c[i], g[i], tm[i], nm[i]
  for (i in fa) printf "%.0f %.0f %s\n", fa[i], n + i, fl[i]
}' |
sort -k1,1nr -k2,2n |
gzip -6
