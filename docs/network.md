# Watching from a computer you don't trust

Leave **Share this library** (Settings → Computers) off on the PC you watch on. Pair by typing the laptop's IPv4 address
and code. Discovery uses a UDP broadcast and the answer can be blocked, including on Windows.
You don't need an incoming exception for Rlex on the watching PC. It starts the TCP connection
to the laptop (normally port 7575), and a stateful firewall lets the replies through.

The following optional settings are for a **watching PC that needs no incoming services**.
Use its local keyboard. They affect other devices too, including remote desktop, file sharing
and games. They cover IPv4 and IPv6 even when the laptop changes addresses or connects over
a VPN. Close existing sessions first. Rlex never runs these commands.

## Windows 11

In PowerShell as administrator, save the local settings once, then block unsolicited incoming
connections even for apps with exceptions, on all profiles.

```powershell
$backup = "$env:USERPROFILE\rlex-firewall.xml"
if (Test-Path $backup) { throw "Keep the existing backup. Undo first." }
Get-NetFirewallProfile | Export-Clixml $backup
Set-NetFirewallProfile -All -Enabled True -DefaultInboundAction Block -AllowInboundRules False
Get-NetFirewallProfile -PolicyStore ActiveStore |
    Format-Table Name,Enabled,DefaultInboundAction,AllowInboundRules
```

Check for True, Block and False on each row. These settings persist. If policy overrides them,
ask the administrator. To undo, in the same administrator account, run

```powershell
Import-Clixml "$env:USERPROFILE\rlex-firewall.xml" | ForEach-Object {
    Set-NetFirewallProfile -Name $_.Name -Enabled $_.Enabled -DefaultInboundAction $_.DefaultInboundAction -AllowInboundRules $_.AllowInboundRules
}
Get-NetFirewallProfile | Format-Table Name,Enabled,DefaultInboundAction,AllowInboundRules
```

## Linux with nftables

This adds a temporary input filter. It leaves loopback, replies, DHCP and essential IPv6
control traffic alone. Existing rules can still block them. It doesn't cover forwarded
traffic to containers or VMs. Use your firewall manager instead if it replaces nftables rules.

```sh
sudo nft -f - <<'RULES'
create table inet rlex_watch
add chain inet rlex_watch input { type filter hook input priority 10; policy drop; }
add rule inet rlex_watch input iifname "lo" accept
add rule inet rlex_watch input ct state established,related accept
add rule inet rlex_watch input udp sport 67 udp dport 68 accept
add rule inet rlex_watch input udp sport 547 udp dport 546 accept
add rule inet rlex_watch input icmpv6 type { nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert } ip6 hoplimit 255 accept
add rule inet rlex_watch input counter drop
RULES
sudo nft list table inet rlex_watch
```

Check for `policy drop` and the rules above. Recheck after a firewall reload. This lasts until
reboot unless saved by your system. Undo with `sudo nft delete table inet rlex_watch`.

## Check both directions

Play a shared video. From another trusted device on the same network, retry a connection
to a service that previously answered on the watching PC. It should now time out. Check
each network separately. A closed port alone proves nothing.

For stronger separation, put the laptop on a guest network with client isolation and no
access to the main LAN. This usually stops direct watching too. If using Tailscale, restrict
the tailnet policy to allow only the watching PC to reach the laptop on TCP 7575 and remove
broader grants in both directions. Check the laptop can't initiate connections back over
Tailscale. Pair using its Tailscale IPv4 address. VPN access can bypass router isolation.

A firewall can't make the laptop trustworthy. It can still send malicious replies or attack
local network protocols. Rlex uses plain HTTP on the LAN. Keep both systems updated and
avoid sharing passwords or other accounts with the laptop.
