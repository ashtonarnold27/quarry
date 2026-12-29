//! Night trains through Europe: a made-up railway with real cities, for the
//! playground and the benchmark.
//!
//! Everything comes from one seed, so that each run makes the same database.

use quarry::date;
use quarry::util::Rng;

/// City, country, platforms.
const STATIONS: [(&str, &str, u32); 36] = [
    ("Amsterdam", "Netherlands", 15),
    ("Athens", "Greece", 9),
    ("Barcelona", "Spain", 14),
    ("Basel", "Switzerland", 25),
    ("Belgrade", "Serbia", 10),
    ("Berlin", "Germany", 14),
    ("Bologna", "Italy", 28),
    ("Brussels", "Belgium", 22),
    ("Bucharest", "Romania", 14),
    ("Budapest", "Hungary", 13),
    ("Cologne", "Germany", 11),
    ("Copenhagen", "Denmark", 12),
    ("Florence", "Italy", 18),
    ("Gothenburg", "Sweden", 16),
    ("Hamburg", "Germany", 14),
    ("Innsbruck", "Austria", 9),
    ("Krakow", "Poland", 10),
    ("Lisbon", "Portugal", 8),
    ("Ljubljana", "Slovenia", 11),
    ("Lyon", "France", 14),
    ("Madrid", "Spain", 24),
    ("Marseille", "France", 16),
    ("Milan", "Italy", 24),
    ("Munich", "Germany", 32),
    ("Naples", "Italy", 25),
    ("Oslo", "Norway", 19),
    ("Paris", "France", 32),
    ("Prague", "Czechia", 16),
    ("Rome", "Italy", 32),
    ("Sofia", "Bulgaria", 11),
    ("Stockholm", "Sweden", 18),
    ("Thessaloniki", "Greece", 8),
    ("Venice", "Italy", 23),
    ("Vienna", "Austria", 12),
    ("Warsaw", "Poland", 8),
    ("Zurich", "Switzerland", 26),
];

/// Two cities, the kilometres and the minutes between them.
const LEGS: [(&str, &str, u32, u32); 52] = [
    ("Amsterdam", "Brussels", 210, 150),
    ("Amsterdam", "Cologne", 260, 175),
    ("Amsterdam", "Hamburg", 470, 330),
    ("Athens", "Thessaloniki", 500, 310),
    ("Barcelona", "Lyon", 640, 420),
    ("Barcelona", "Madrid", 620, 390),
    ("Barcelona", "Marseille", 505, 350),
    ("Basel", "Cologne", 490, 330),
    ("Basel", "Paris", 525, 340),
    ("Basel", "Zurich", 87, 60),
    ("Belgrade", "Budapest", 375, 450),
    ("Belgrade", "Ljubljana", 535, 560),
    ("Belgrade", "Sofia", 395, 520),
    ("Berlin", "Cologne", 575, 360),
    ("Berlin", "Hamburg", 290, 160),
    ("Berlin", "Munich", 625, 400),
    ("Berlin", "Prague", 350, 270),
    ("Berlin", "Warsaw", 570, 380),
    ("Bologna", "Florence", 100, 60),
    ("Bologna", "Milan", 215, 135),
    ("Bologna", "Venice", 160, 110),
    ("Brussels", "Cologne", 225, 140),
    ("Brussels", "Paris", 315, 180),
    ("Bucharest", "Budapest", 875, 930),
    ("Bucharest", "Sofia", 405, 590),
    ("Budapest", "Vienna", 260, 165),
    ("Cologne", "Paris", 535, 330),
    ("Copenhagen", "Gothenburg", 315, 230),
    ("Copenhagen", "Hamburg", 340, 290),
    ("Copenhagen", "Stockholm", 615, 340),
    ("Florence", "Rome", 280, 150),
    ("Gothenburg", "Oslo", 345, 235),
    ("Gothenburg", "Stockholm", 455, 210),
    ("Innsbruck", "Munich", 170, 110),
    ("Innsbruck", "Venice", 390, 330),
    ("Innsbruck", "Zurich", 285, 215),
    ("Krakow", "Prague", 535, 430),
    ("Krakow", "Vienna", 465, 390),
    ("Krakow", "Warsaw", 295, 165),
    ("Lisbon", "Madrid", 625, 610),
    ("Ljubljana", "Venice", 245, 270),
    ("Ljubljana", "Vienna", 385, 370),
    ("Lyon", "Marseille", 315, 130),
    ("Lyon", "Milan", 435, 330),
    ("Lyon", "Paris", 465, 180),
    ("Milan", "Zurich", 280, 200),
    ("Munich", "Vienna", 435, 270),
    ("Munich", "Zurich", 315, 235),
    ("Naples", "Rome", 225, 110),
    ("Oslo", "Stockholm", 520, 330),
    ("Prague", "Vienna", 400, 245),
    ("Sofia", "Thessaloniki", 330, 420),
];

/// Name, operator, berths.
const TRAINS: [(&str, &str, u32); 14] = [
    ("Aurora", "Nordlys Rail", 180),
    ("Blue Danube", "Alpenbahn", 220),
    ("Canopus", "Alpenbahn", 160),
    ("Corvus", "Mitteleuropa Express", 240),
    ("Lyra", "Mitteleuropa Express", 200),
    ("Meridian", "Lumière de Nuit", 260),
    ("Moonstone", "Lumière de Nuit", 140),
    ("Night Heron", "Nordlys Rail", 210),
    ("Orion", "Mitteleuropa Express", 300),
    ("Pleiades", "Sud Notte", 190),
    ("Polaris", "Nordlys Rail", 230),
    ("Selene", "Sud Notte", 170),
    ("Sirocco", "Sud Notte", 210),
    ("Vega", "Alpenbahn", 250),
];

const FIRST_NAMES: [&str; 40] = [
    "Ada", "Agnes", "Amir", "Anton", "Astrid", "Bruno", "Carla", "Chiara", "Dario", "Edith",
    "Elena", "Emil", "Farida", "Felix", "Greta", "Hugo", "Ines", "Ivo", "Jonas", "Katya", "Lars",
    "Leila", "Luca", "Maja", "Marek", "Mira", "Nadia", "Nils", "Noor", "Oskar", "Petra", "Rafael",
    "Rosa", "Samir", "Sofia", "Tomas", "Vera", "Viktor", "Yara", "Zeno",
];

const LAST_NAMES: [&str; 32] = [
    "Almeida",
    "Andersen",
    "Bauer",
    "Bianchi",
    "Costa",
    "Dubois",
    "Eriksen",
    "Fischer",
    "Garcia",
    "Horvat",
    "Ivanov",
    "Jansen",
    "Keller",
    "Kowalski",
    "Laurent",
    "Lindqvist",
    "Marino",
    "Moreau",
    "Novak",
    "Okafor",
    "Papadakis",
    "Petrov",
    "Popescu",
    "Ricci",
    "Rossi",
    "Santos",
    "Schmidt",
    "Silva",
    "Sorensen",
    "Varga",
    "Weber",
    "Zielinski",
];

const SCHEMA: &str = "\
CREATE TABLE stations (
  id INTEGER PRIMARY KEY, city TEXT NOT NULL UNIQUE, country TEXT NOT NULL,
  platforms INTEGER NOT NULL
);
CREATE TABLE legs (
  id INTEGER PRIMARY KEY, origin INTEGER NOT NULL REFERENCES stations,
  destination INTEGER NOT NULL REFERENCES stations, km INTEGER NOT NULL, minutes INTEGER NOT NULL,
  UNIQUE (origin, destination)
);
CREATE TABLE trains (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, operator TEXT NOT NULL,
  berths INTEGER NOT NULL CHECK (berths > 0)
);
CREATE TABLE trips (
  id INTEGER PRIMARY KEY, train INTEGER NOT NULL REFERENCES trains,
  leg INTEGER NOT NULL REFERENCES legs, day DATE NOT NULL, delay INTEGER
);
CREATE TABLE passengers (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, country TEXT NOT NULL, born DATE
);
CREATE TABLE tickets (
  id INTEGER PRIMARY KEY, trip INTEGER NOT NULL REFERENCES trips,
  passenger INTEGER NOT NULL REFERENCES passengers ON DELETE CASCADE,
  class TEXT NOT NULL, price REAL NOT NULL, booked DATE NOT NULL
)";

const INDEXES: &str = "\
CREATE INDEX trips_day ON trips (day);
CREATE INDEX trips_leg ON trips (leg);
CREATE INDEX tickets_trip ON tickets (trip);
CREATE INDEX tickets_passenger ON tickets (passenger)";

/// The statements that make the database. A scale of 1 has 40,000 tickets.
pub fn night_trains(scale: f64) -> Vec<String> {
    let mut rng = Rng::new(7);
    let count = |n: f64| (n * scale).ceil() as u64;
    let quoted = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let station = |city: &str| 1 + STATIONS.iter().position(|s| s.0 == city).expect("it is listed");
    let mut statements: Vec<String> = SCHEMA.split(";\n").map(Into::into).collect();
    let mut fill = |table: &str, rows: Vec<String>| {
        for rows in rows.chunks(1000) {
            statements.push(format!("INSERT INTO {table} VALUES {}", rows.join(", ")));
        }
    };

    let rows = STATIONS.iter().zip(1..);
    let row = |((city, country, platforms), id): (&(&str, &str, u32), i32)| {
        format!("({id}, {}, {}, {platforms})", quoted(city), quoted(country))
    };
    fill("stations", rows.map(row).collect());
    let both = LEGS.iter().flat_map(|&(a, b, km, m)| [(a, b, km, m), (b, a, km, m)]);
    let row = |((a, b, km, minutes), id): ((&str, &str, u32, u32), i32)| {
        format!("({id}, {}, {}, {km}, {minutes})", station(a), station(b))
    };
    fill("legs", both.zip(1..).map(row).collect());
    let row = |((name, operator, berths), id): (&(&str, &str, u32), i32)| {
        format!("({id}, {}, {}, {berths})", quoted(name), quoted(operator))
    };
    fill("trains", TRAINS.iter().zip(1..).map(row).collect());

    // Some things are more popular than others, so squares of random numbers
    // pick them. That gives the planner something to find out.
    let mut skewed = |n: u64| {
        let x = rng.below(1 << 20) as f64 / f64::from(1 << 20);
        (x * x * n as f64) as u64
    };
    let start = date::from_ymd(2025, 1, 1).expect("it is a date");
    let (trips, passengers) = (count(8_000.0), count(3_000.0));
    let mut days = Vec::new();
    let mut legs = Vec::new();
    let mut rows = Vec::new();
    for id in 1..=trips {
        let day = start + ((id - 1) * 365 / trips) as i32;
        let leg = skewed(LEGS.len() as u64 * 2);
        let late = skewed(100);
        // A cancelled trip has no delay.
        let delay = match late {
            0 => "NULL".to_owned(),
            1..40 => "0".to_owned(),
            _ => (skewed(120) + 1).to_string(),
        };
        let train = 1 + (leg * 5 + skewed(4)) % TRAINS.len() as u64;
        rows.push(format!("({id}, {train}, {}, '{}', {delay})", leg + 1, date::format(day)));
        days.push(day);
        legs.push(LEGS[leg as usize / 2].2);
    }
    fill("trips", rows);

    let mut countries: Vec<_> = STATIONS.iter().map(|s| s.1).collect();
    countries.sort_unstable();
    countries.dedup();
    let mut rows = Vec::new();
    for id in 1..=passengers {
        let first = FIRST_NAMES[rng.below(FIRST_NAMES.len() as u64) as usize];
        let last = LAST_NAMES[rng.below(LAST_NAMES.len() as u64) as usize];
        let country = countries[rng.below(countries.len() as u64) as usize];
        let born = match rng.below(12) {
            0 => "NULL".to_owned(),
            _ => format!("'{}'", date::format(start - 6_600 - rng.below(22_000) as i32)),
        };
        rows.push(format!("({id}, '{first} {last}', '{country}', {born})"));
    }
    fill("passengers", rows);

    let mut rows = Vec::new();
    for id in 1..=count(40_000.0) {
        let trip = rng.below(trips);
        let x = rng.below(1 << 20) as f64 / f64::from(1 << 20);
        let passenger = 1 + (x * x * passengers as f64) as u64;
        let (class, factor) = match rng.below(10) {
            0 => ("suite", 0.75),
            1..=3 => ("sleeper", 0.4),
            4..=6 => ("couchette", 0.25),
            _ => ("seat", 0.1),
        };
        let price = 12.0 + f64::from(legs[trip as usize]) * factor + rng.below(40) as f64 / 4.0;
        let price = (price * 4.0).round() / 4.0;
        let booked = date::format(days[trip as usize] - rng.below(90) as i32);
        rows.push(format!("({id}, {}, {passenger}, '{class}', {price:?}, '{booked}')", trip + 1));
    }
    fill("tickets", rows);
    statements.extend(INDEXES.split(";\n").map(Into::into));
    statements.push("ANALYZE".into());
    statements
}
