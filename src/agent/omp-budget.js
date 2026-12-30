// The launcher supplies budget and previous (completed runs) above this module.
export default function (omp) {
  let fresh = previous;
  let notified = 0;
  omp.on('message_end', ({ message }) => {
    if (message.role === 'assistant') fresh += message.usage?.input ?? 0;
  });
  omp.on('tool_result', ({ content }) => {
    const percent = Math.floor(fresh * 100 / budget);
    const level = percent >= 100 ? 100 : percent >= 85 ? 85 : percent >= 60 ? 60 : 0;
    if (level <= notified) return;
    notified = level;
    const action = level === 100
      ? 'Report the overrun and its cause to your parent in your summary.'
      : level === 85 ? 'Focus on implementation and verification.'
      : 'Stop broad exploration; use targeted reads only.';
    const text = `Kanban fresh input: ${fresh}/${budget} (${percent}%). ${action} Never skip required checks.`;
    return { content: [...content, { type: 'text', text }] };
  });
}
