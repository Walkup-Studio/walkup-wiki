const syncTime = document.querySelector("time[data-unix-seconds]");
if (syncTime) {
  const instant = new Date(Number(syncTime.dataset.unixSeconds) * 1000);
  if (Number.isFinite(instant.getTime())) {
    syncTime.dateTime = instant.toISOString();
    syncTime.textContent = new Intl.DateTimeFormat(undefined, {
      dateStyle: "medium",
      timeStyle: "long",
    }).format(instant);
  }
}
