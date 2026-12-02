use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Instant};
use wavegen::{PeriodicFunction, wf};

const RESULTS_HTML: &str = include_str!("../results.html");
const SAMPLE_RATE: f64 = 32_000.0_f64;
const FREQUENCY: f64 = 2000.0_f64;
const AMPLITUDE: f64 = 0.5_f64;
const NUM_SAMPLES: usize = 400;
const TIME_SCALE_MS: f64 = NUM_SAMPLES as f64 / SAMPLE_RATE * 1000.0;

struct RCintegrator {
    v_out: f64,
    dt: f64,
    r_in: f64,
    r_f: f64,
    c_f: f64
}

impl RCintegrator {
    fn new(sample_rate: f64, r_in: f64, r_f: f64, c_f: f64) -> Self {
        Self {
            v_out: 0.0,
            dt: 1.0 / sample_rate,
            r_in,
            r_f,
            c_f
        }
    }

    fn update(&mut self, v_in: f64) -> f64 {
        let i_in = v_in / self.r_in;
        let i_f = self.v_out / self.r_f;
        let i_c = i_in + i_f;
        let dv_dt = -i_c / self.c_f;
        self.v_out += dv_dt * self.dt;
        self.v_out
    }
}

fn main() {
    let pulse = PeriodicFunction::custom(
        move |t| {
            let phase = (t * FREQUENCY as f32) % 1.0;
            if phase < 0.1 {
                AMPLITUDE as f32
            // } else if phase < 0.2 {
            //     -AMPLITUDE as f32
            } else {
                0.0
            }
        });
    let waveform = wf!(f64, SAMPLE_RATE as f32, pulse);

    let samples: Vec<f64> = waveform.iter().take(NUM_SAMPLES).collect();

    let mut integrated: Vec<f64> = Vec::with_capacity(samples.len());
    let mut integral: f64 = 0.0;
    let mut prev: f64 = 0.0;
    let dt: f64 = 1.0/SAMPLE_RATE;
    let start = Instant::now();
    for val in &samples {
        integral += ((*val + prev) / 2.0) * dt;
        integrated.push(integral);
        prev = *val;
    }
    let end = Instant::now();
    let duration = end.duration_since(start);
    println!("Integration took: {:?} microseconds", duration.as_micros());
    println!("Time per sample: {:?} microseconds", duration.as_micros() as f64 / samples.len() as f64);

    let listener = TcpListener::bind("127.0.0.1:7878").unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        handle_connection(&mut stream, &samples, &integrated);
    }

    println!("Integrated samples: {:?}", &integrated[..1000]);
    println!("Larget value of integrated samples: {}", integrated.iter().cloned().fold(f64::MIN, f64::max));
    println!("Smallest value of integrated samples: {}", integrated.iter().cloned().fold(f64::MAX, f64::min));

    println!("******************Now using RC integrator****************");
    let mut rc_integrator = RCintegrator::new(SAMPLE_RATE, 10_000.0, 10_000.0, 10e-9);
    let rc_integrated: Vec<f64> = samples
        .iter()
        .map(|&v| rc_integrator.update(v))
        .collect();

    let steady_state = &rc_integrated[400..];
    println!("RC Integrated samples: {:?}", &steady_state[..1000]);
    println!("Larget value of RC integrated samples: {}", steady_state.iter().cloned().fold(f64::MIN, f64::max));
    println!("Smallest value of RC integrated samples: {}", steady_state.iter().cloned().fold(f64::MAX, f64::min));
}

fn handle_connection(mut stream: &std::net::TcpStream, data: &Vec<f64>, integrated: &Vec<f64>) {
    println!("Data: {:?}", &data[..100]);
    println!("Integrated: {:?}", &integrated[..100]);
    let buf_reader = BufReader::new(stream);
    let http_request: String = buf_reader
        .lines()
        .next()
        .unwrap()
        .unwrap();

    let mut index = 0;

    if http_request == "GET / HTTP/1.1" {
        let status_line = "HTTP/1.1 200 OK";
        let contents = RESULTS_HTML.replace("ARGS_HERE", &format!("Sample Rate: {} Hz, Frequency: {} Hz, Samples: {} ({} ms)", SAMPLE_RATE, FREQUENCY, NUM_SAMPLES, TIME_SCALE_MS));
        let length = contents.len();
        let response = format!("{status_line}\r\nContent-Length: {length}\r\n\r\n{contents}");
        stream.write_all(response.as_bytes()).unwrap();
    } else if http_request == "GET /data HTTP/1.1" {
        let status_line = "HTTP/1.1 200 OK";
        let items: Vec<String> = data
            .iter()
            .zip(integrated.iter())
            .map(|(v, r)| {
                let current_index = index;
                index += 1;
                format!(
                    r#"{{"t":"{}","v":{},"r":{}}}"#,
                    current_index,
                    v,
                    r
                )
            })
            .collect();
        let json_string = format!("[{}]", items.join(","));
        let length = json_string.len();
        let response = format!("{status_line}\r\nContent-Length: {length}\r\n\r\n{json_string}");
        stream.write_all(response.as_bytes()).unwrap();
    } else {
        let status_line = "HTTP/1.1 404 NOT FOUND";
        let contents = fs::read_to_string("404.html").unwrap();
        let length = contents.len();
        let response = format!("{status_line}\r\nContent-Length: {length}\r\n\r\n{contents}");
        stream.write_all(response.as_bytes()).unwrap();
    }
    
}