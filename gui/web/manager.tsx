// Agent Manager surface. This first version only routes to the editor;
// the full manager (inbox, agents, workflows, plans, approvals) follows.

import type { JSX } from 'preact';
import { WorkflowLauncher } from './agent.tsx';
import { surface } from './state.ts';
import { Empty, Icon } from './ui.tsx';

export function AgentManager(): JSX.Element {
  return (
    <div class="manager">
      <Empty icon="organization" title="Agent Manager">
        <button class="btn" onClick={() => (surface.value = 'editor')}>
          <Icon name="code" /> Back to Editor
        </button>
      </Empty>
    </div>
  );
}

export function WorkflowsSideView(): JSX.Element {
  return (
    <div class="side-view">
      <div class="side-header">
        <span>Workflows</span>
      </div>
      <div class="side-scroll pad-x">
        <WorkflowLauncher />
      </div>
    </div>
  );
}

export function HarnessSideView(): JSX.Element {
  return (
    <div class="side-view">
      <div class="side-header">
        <span>Harness</span>
      </div>
    </div>
  );
}
