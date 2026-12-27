async function fetchState() {
  const res = await fetch('/api/state');
  if (!res.ok) return;
  const s = await res.json();

  const badge = document.getElementById('mode-badge');
  badge.className = 'badge';
  if (!s.session_id) {
    badge.textContent = 'Idle';
    badge.classList.add('badge-idle');
  } else if (s.can_control) {
    badge.textContent = 'Cast + Control';
    badge.classList.add('badge-control');
  } else {
    badge.textContent = 'Cast Only';
    badge.classList.add('badge-cast-only');
  }

  document.getElementById('session-state').textContent = s.state;
  document.getElementById('session-id').textContent = s.session_id || '—';
  document.getElementById('video-frames').textContent = String(s.frames_received);
  document.getElementById('audio-counts').textContent = `${s.audio_game_packets} / ${s.audio_mic_packets}`;
  document.getElementById('diag-ips').textContent = (s.lan_ips && s.lan_ips.length) ? s.lan_ips.join(', ') : 'None detected';
  document.getElementById('diag-sleep').textContent = s.sleep_inhibit_active ? 'Active (PC Sleep Inhibited)' : 'Inactive';
  document.getElementById('diag-fw').textContent = s.firewall_rule_present === true ? 'Configured' : (s.firewall_rule_present === false ? 'Rule Missing' : 'OS Managed');
  document.getElementById('diag-hint').textContent = s.ap_isolation_warning || s.firewall_hint || '';

  const banner = document.getElementById('anticheat-banner');
  const showBanner = Boolean(s.session_id && s.can_control && !s.anticheat_acknowledged);
  banner.classList.toggle('hidden', !showBanner);

  document.getElementById('end-session-btn').disabled = !s.session_id || s.state === 'Terminated';
  document.getElementById('keymap-select').disabled = !s.can_control;
  document.getElementById('test-control-btn').disabled = !(s.can_control && s.anticheat_acknowledged);

  const ctrlStatus = document.getElementById('control-status');
  if (!s.session_id) {
    ctrlStatus.textContent = 'Waiting for an Android Cast + Control session...';
  } else if (!s.can_control) {
    ctrlStatus.textContent = 'Cast Only session: remote control and keymaps are disabled.';
  } else if (!s.anticheat_acknowledged) {
    ctrlStatus.textContent = 'Acknowledge the Anti-Cheat warning above to enable input control.';
  } else {
    ctrlStatus.textContent = `Control active (${s.control_dispatched} events dispatched).`;
  }

  populateAudioSelects(s.audio_endpoints || []);
}

let endpointsPopulated = false;
function populateAudioSelects(endpoints) {
  if (endpointsPopulated || endpoints.length === 0) return;
  endpointsPopulated = true;
  for (const id of ['route-game', 'route-mic', 'route-alerts']) {
    const sel = document.getElementById(id);
    sel.innerHTML = '';
    for (const ep of endpoints) {
      const opt = document.createElement('option');
      opt.value = ep.id;
      opt.textContent = ep.label;
      if (ep.is_default) opt.selected = true;
      sel.appendChild(opt);
    }
  }
}

document.getElementById('ack-anticheat-btn').addEventListener('click', async () => {
  await fetch('/api/anticheat/ack', { method: 'POST' });
  await fetchState();
});

document.getElementById('end-session-btn').addEventListener('click', async () => {
  await fetch('/api/session/disconnect', { method: 'POST' });
  await fetchState();
});

document.getElementById('test-control-btn').addEventListener('click', async () => {
  await fetch('/api/control/test-tap', { method: 'POST' });
  await fetchState();
});

for (const [elId, track] of [['route-game', 'game'], ['route-mic', 'mic'], ['route-alerts', 'alerts']]) {
  document.getElementById(elId).addEventListener('change', async (e) => {
    await fetch('/api/audio/route', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ track, device_id: e.target.value })
    });
  });
}

setInterval(fetchState, 1000);
fetchState();
