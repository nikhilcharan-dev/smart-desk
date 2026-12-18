const express = require('express');
const mongoose = require('mongoose');

const app = express();
if (process.env.CRASH_ON_START) throw new Error('asked to crash');
if (process.env.MONGO_URI) mongoose.connect(process.env.MONGO_URI).catch((e) => console.error('mongo:', e.message));

app.get('/api/hello', (req, res) => {
  res.json({ greeting: process.env.GREETING || 'hello', mongo: mongoose.connection.readyState === 1 });
});

app.listen(process.env.PORT || 5000, () => console.log('api listening'));
