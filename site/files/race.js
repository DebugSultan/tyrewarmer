// Two tyres that get warm for as long as the game takes to load, in real time.
const race = document.querySelector(".race"), lanes = [...race.querySelectorAll(".lane")], buttons = [...race.querySelectorAll("[data-times]")];
const write = (n) => n.toLocaleString(document.documentElement.lang, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
let began = 0, times = [], frame = 0;

function draw(now) {
  const t = (now - began) / 1000;
  lanes.forEach((lane, i) => {
    const done = t >= times[i], pieces = lane.querySelectorAll(".band path"), lit = done ? pieces.length : Math.floor((t / times[i]) * pieces.length);
    pieces.forEach((p, k) => p.classList.toggle("on", k < lit));
    lane.querySelector("text").textContent = write(done ? times[i] : t);
    if (lane.classList.contains("done") !== done) {
      lane.classList.toggle("done", done);
      lane.querySelector("span").textContent = done ? race.dataset.ready : race.dataset.loading;
    }
  });
  frame = t < Math.max(...times) ? requestAnimationFrame(draw) : 0;
}

function start(button) {
  cancelAnimationFrame(frame);
  for (const b of buttons) b.setAttribute("aria-pressed", b === button);
  race.querySelector("h2").textContent = button.dataset.title;
  times = button.dataset.times.split(" ").map(Number);
  lanes.forEach((l) => { l.classList.remove("done"); l.querySelector("span").textContent = race.dataset.loading; });
  began = performance.now();
  frame = requestAnimationFrame(draw);
}

race.querySelector(".pick").hidden = false;
for (const b of buttons) b.addEventListener("click", () => start(b));
start(buttons[0]);
