export function groupHeading(groups, previous) {
  if (!groups.length || (
    groups.length === previous.length &&
    groups.every((group, index) => group.field === previous[index].field && group.value === previous[index].value)
  )) return null;
  return groups
    .map((group) => `${group.field.replaceAll('_', ' ')}: ${group.display || group.value || '(empty)'}`)
    .join(' / ');
}
