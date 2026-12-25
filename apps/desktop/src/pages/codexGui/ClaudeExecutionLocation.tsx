import { useState } from 'react';
import { Dropdown } from 'antd';
import { Check, ChevronDown } from 'lucide-react';
import { uiText } from '../../../../../shared/localization/uiText';
import type { AgentHub } from '../../../../../shared/cli-gui/useAgentHub';
import type { CliRemoteTarget } from '../../../../../shared/cli-gui/types';
import { sshLabel, type SshProfile } from '../../../../../shared/terminal/sshProfiles';
import { desktopSshProfiles } from '../../api/sshProfiles';
import styles from './ComposerExtras.module.less';

export function ClaudeExecutionLocation({ hub }: { hub: AgentHub }) {
  const [profiles, setProfiles] = useState<SshProfile[]>([]);
  const [loading, setLoading] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const remoteTarget = hub.state.remoteTarget;
  const selected = remoteTarget ? profiles.find(profile => profile.id === remoteTarget.profileId) : undefined;
  const selectedLabel = selected ? selected.name : remoteTarget?.profileName ?? uiText('client.cliGui.thisComputer');
  const loadProfiles = async () => {
    if (loaded || loading) return;
    setLoading(true);
    try {
      const values = await desktopSshProfiles.list();
      setProfiles(values.filter(profile => Number.isSafeInteger(profile.revision) && (profile.revision ?? 0) > 0));
      setLoaded(true);
    } catch (error) { hub.controller.report(error); }
    finally { setLoading(false); }
  };
  const items = [
    { key: 'local', label: uiText('client.cliGui.thisComputer') },
    ...(profiles.length ? profiles.map(profile => ({
      key: profile.id,
      label: `${profile.name} · ${sshLabel(profile)}`,
    })) : [{ key: 'profiles-empty', label: uiText('client.ssh.noSavedConnections'), disabled: true }]),
  ];

  return <Dropdown trigger={['click']} placement="topLeft" onOpenChange={open => {
    if (open) void loadProfiles();
  }} menu={{
    selectedKeys: [remoteTarget?.profileId ?? 'local'],
    items,
    onClick: ({ key }) => {
      if (key === 'local') hub.controller.setRemoteTarget(undefined);
      else {
        const profile = profiles.find(item => item.id === key);
        if (profile?.revision) {
          const target: CliRemoteTarget = { profileId: profile.id, profileName: profile.name,
            profileRevision: profile.revision };
          hub.controller.setRemoteTarget(target);
        }
      }
    },
  }}>
    <button type="button" className={styles.executionLocation} disabled={hub.state.busy}
      aria-label={uiText('client.cliGui.executionLocation')} aria-haspopup="menu">
      <span>{uiText('client.cliGui.executionLocation')} · {selectedLabel}</span>
      <ChevronDown size={13} aria-hidden="true" />
      {remoteTarget && <Check size={13} aria-hidden="true" />}
    </button>
  </Dropdown>;
}
