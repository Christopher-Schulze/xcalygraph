const express = require('express');
const service = require('./service');

const router = express.Router();
router.get('/:slug', service.show);
router.delete('/:slug/favorite', async (req, res) => {
  res.json(await service.unfavorite(req.params.slug));
});
router.route('/').post(service.create);
// router.get('/old', service.old);
const cache = new Map();
cache.get('/:slug', service.old);
module.exports = router;
